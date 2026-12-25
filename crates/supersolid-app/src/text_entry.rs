//! Small single-line editors with an end caret and optional whole-text selection.
//! Validate an entire input before mutation so rejected paste never loses text.
use crate::app::Field;
use unicode_segmentation::UnicodeSegmentation;

pub(crate) const MAX_BYTES: usize = 128;

#[derive(Clone, Copy)]
pub(crate) enum EntryKind {
    Name,
    /// A number, expression or word in one of the inspector's fields. Each
    /// field knows its own units, so it says what is wrong when the text is
    /// entered rather than swallowing characters here.
    Expression,
    /// A number typed during a transform, where other letters are commands.
    Transform,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum InputError {
    UnsupportedCharacter,
    TooLong,
}

pub(crate) fn insert(
    text: &mut String,
    selected: &mut bool,
    input: &str,
    kind: EntryKind,
) -> Result<bool, InputError> {
    if input.is_empty() {
        return Ok(false);
    }
    if !input.chars().all(|c| match kind {
        EntryKind::Name | EntryKind::Expression => !c.is_control(),
        EntryKind::Transform => crate::transform::numeric_input_char(c),
    }) {
        return Err(InputError::UnsupportedCharacter);
    }
    let retained = if *selected { 0 } else { text.len() };
    if input.len() > MAX_BYTES.saturating_sub(retained) {
        return Err(InputError::TooLong);
    }
    if *selected {
        text.clear();
    }
    text.push_str(input);
    *selected = false;
    Ok(true)
}

#[derive(Clone, Copy)]
pub(crate) enum Erase {
    Backspace,
    PreviousWord,
    ToStart,
    Delete,
}

pub(crate) fn erase(text: &mut String, selected: &mut bool, how: Erase) -> bool {
    let before = text.len();
    if *selected || matches!(how, Erase::ToStart) {
        text.clear();
    } else {
        match how {
            // One character as a reader sees it: an emoji or an accented
            // letter goes whole, however many code points spell it.
            Erase::Backspace => {
                let last = text.grapheme_indices(true).next_back();
                text.truncate(last.map_or(0, |(index, _)| index));
            }
            Erase::PreviousWord => {
                let trimmed = text.trim_end_matches(char::is_whitespace).len();
                text.truncate(trimmed);
                // Combining marks follow their letter, so a cluster's first
                // character says what kind it is.
                let kind = |cluster: &str| {
                    let c = cluster.chars().next().unwrap_or(' ');
                    (!c.is_whitespace()).then_some(c.is_alphanumeric() || c == '_')
                };
                if let Some(last) = text.graphemes(true).next_back() {
                    let word = kind(last);
                    let start = text
                        .grapheme_indices(true)
                        .rev()
                        .take_while(|(_, cluster)| kind(cluster) == word)
                        .last()
                        .map(|(index, _)| index)
                        .unwrap_or(text.len());
                    text.truncate(start);
                }
            }
            // The caret is at the end, so forward delete only removes a selection.
            Erase::Delete | Erase::ToStart => {}
        }
    }
    *selected = false;
    text.len() != before
}

/// The feature section's fields in Tab order.
const FEATURE_FIELDS: [Field; crate::timeline::params::ORDER.len()] = {
    let mut fields = [Field::Name; crate::timeline::params::ORDER.len()];
    let mut index = 0;
    while index < fields.len() {
        fields[index] = Field::Feature(crate::timeline::params::ORDER[index]);
        index += 1;
    }
    fields
};

/// Step through a cycle of fields to the next one on screen, or stay on
/// `current` when it is the only one.
fn next_available<F: Copy + PartialEq>(
    current: F,
    next: impl Fn(F) -> F,
    available: impl Fn(F) -> bool,
) -> F {
    let mut field = next(current);
    while field != current && !available(field) {
        field = next(field);
    }
    field
}

/// Tab stays in the current inspector section and skips controls hidden by the
/// current shader, texture configuration or viewport mode.
pub(crate) fn next_field(
    current: Field,
    backwards: bool,
    available: impl Fn(Field) -> bool,
) -> Field {
    use Field::*;
    let group: &[Field] = match current {
        Name | Translation(_) | Rotation(_) | Scale(_) | Dimensions(_) => &[
            Name,
            Translation(0),
            Translation(1),
            Translation(2),
            Rotation(0),
            Rotation(1),
            Rotation(2),
            Scale(0),
            Scale(1),
            Scale(2),
            Dimensions(0),
            Dimensions(1),
            Dimensions(2),
        ],
        Color(_) | Roughness | Metallic | Ior | Emission | TextureScale(_) | TextureOffset(_)
        | NormalStrength => &[
            Color(0),
            Color(1),
            Color(2),
            Roughness,
            Metallic,
            Ior,
            Emission,
            TextureScale(0),
            TextureScale(1),
            TextureOffset(0),
            TextureOffset(1),
            NormalStrength,
        ],
        Samples | Bounces | Exposure | WorldStrength | DenoiseStart => {
            &[Samples, Bounces, Exposure, WorldStrength, DenoiseStart]
        }
        // The adjust panel shows one value: Tab stays on it rather than
        // reaching a hidden field.
        CadAdjust(_) => return current,
        PreviewRotation | PreviewStrength | PreviewOpacity | PreviewBlur => &[
            PreviewRotation,
            PreviewStrength,
            PreviewOpacity,
            PreviewBlur,
        ],
        Feature(_) => &FEATURE_FIELDS,
        Prop(prop) => prop.group(),
        Model(field) => {
            return Model(next_available(
                field,
                |field| field.next(backwards),
                |field| available(Model(field)),
            ));
        }
        Sculpt(field) => {
            return Sculpt(next_available(
                field,
                |field| field.next(backwards),
                |field| available(Sculpt(field)),
            ));
        }
    };
    let Some(index) = group.iter().position(|field| *field == current) else {
        return current;
    };
    (1..=group.len())
        .map(|step| {
            let offset = if backwards { group.len() - step } else { step };
            group[(index + offset) % group.len()]
        })
        .find(|field| available(*field))
        .unwrap_or(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_stays_on_the_adjust_panels_only_field() {
        use crate::cad_tools::AdjustParam;
        for param in [AdjustParam::Distance, AdjustParam::Angle] {
            let field = Field::CadAdjust(param);
            assert_eq!(next_field(field, false, |_| true), field);
            assert_eq!(next_field(field, true, |_| true), field);
        }
    }

    #[test]
    fn paste_replaces_all_or_appends_without_losing_rejected_input() {
        let mut text = "25mm".to_owned();
        let mut selected = true;
        assert_eq!(
            insert(&mut text, &mut selected, "1/8in", EntryKind::Expression),
            Ok(true)
        );
        assert_eq!(text, "1/8in");
        assert!(!selected);
        assert_eq!(
            insert(&mut text, &mut selected, "+2mm", EntryKind::Expression),
            Ok(true)
        );
        assert_eq!(text, "1/8in+2mm");
        for (input, kind) in [
            ("2mm\n3mm", EntryKind::Expression),
            ("2mm\n3mm", EntryKind::Transform),
            // Letters are axis keys during a transform.
            ("1;2", EntryKind::Transform),
            ("4xyz", EntryKind::Transform),
        ] {
            selected = true;
            assert_eq!(
                insert(&mut text, &mut selected, input, kind),
                Err(InputError::UnsupportedCharacter)
            );
            assert_eq!(text, "1/8in+2mm");
            assert!(selected);
        }
    }

    #[test]
    fn fields_take_every_unit_they_show() {
        use crate::props::Prop;
        use crate::ui::light_inspector::LightProp;
        use crate::ui::material_tab::MaterialProp;
        use crate::ui::render_tab::RenderProp;
        for (prop, input, value) in [
            (Prop::Light(LightProp::Power), "500 W", 500.),
            (Prop::Light(LightProp::Strength), "3 W/m²", 3.),
            (Prop::Light(LightProp::Temperature), "5600K", 5600.),
            (Prop::Light(LightProp::SpotBlend), "15%", 15.),
            (Prop::Light(LightProp::SpotAngle), "45°", 45.),
            (Prop::Render(RenderProp::Exposure), "1.5 EV", 1.5),
            (Prop::Render(RenderProp::OutputWidth), "1920 px", 1920.),
            (Prop::Render(RenderProp::Samples), "1,024", 1024.),
            (Prop::Render(RenderProp::NoiseThreshold), "Off", 0.),
            (Prop::Render(RenderProp::IndirectClamp), "off", 0.),
            (
                Prop::Material(MaterialProp::ThinFilmThickness),
                "0.5 µm",
                500.,
            ),
            (
                Prop::Material(MaterialProp::ThinFilmThickness),
                "0.5um",
                500.,
            ),
            (Prop::Material(MaterialProp::Opacity), "50%", 50.),
        ] {
            // Pasted whole, then typed a character at a time.
            let mut text = String::new();
            let mut selected = false;
            assert_eq!(
                insert(&mut text, &mut selected, input, EntryKind::Expression),
                Ok(true),
                "{input}"
            );
            assert_eq!(prop.parse(&text), Some(value), "{input}");
            text.clear();
            for c in input.chars() {
                let typed = insert(
                    &mut text,
                    &mut selected,
                    &c.to_string(),
                    EntryKind::Expression,
                );
                assert_eq!(typed, Ok(true), "{input}");
            }
            assert_eq!(prop.parse(&text), Some(value), "{input}");
        }
    }

    #[gpui::test]
    fn fields_outside_the_property_rows_take_their_units_too(cx: &mut gpui::TestAppContext) {
        use crate::cad_tools::AdjustParam;
        use crate::edit_tools::{ModelField, ToolParam};
        use crate::timeline::{FeatureField, params};
        use crate::ui::modifiers::{ModParam, ModifierType};
        let mut f = crate::test_studio::Fixture::new(cx);
        f.update(|s, _, cx| {
            s.add_modifier(ModifierType::Array, cx).unwrap();
            s.add_modifier(ModifierType::Screw, cx).unwrap();
        });
        let turn = Field::Model(ModelField::Modifier(1, ModParam::ScrewAngle));
        assert_eq!(f.read(|s| s.field_value(turn)), "360°");
        for (field, typed, value) in [
            (Field::Rotation(0), "45°", Some(45.)),
            (Field::Rotation(1), "0.5rad", Some(0.5_f32.to_degrees())),
            (turn, "90°", Some(90.)),
            (
                Field::Model(ModelField::Modifier(0, ModParam::ArrayOffsetX)),
                "2×",
                Some(2.),
            ),
            (Field::PreviewRotation, "45°", Some(45.)),
            (Field::PreviewStrength, "1.5×", Some(1.5)),
            (Field::PreviewOpacity, "50%", Some(50.)),
            (Field::PreviewBlur, "25 %", Some(25.)),
            (Field::NormalStrength, "0.5×", Some(0.5)),
            (Field::DenoiseStart, "16 spp", Some(16.)),
            // There is no tool or operation here for these to change, but
            // the field takes the text and closes.
            (
                Field::Model(ModelField::Tool(ToolParam::SpinAngle)),
                "90°",
                None,
            ),
            (Field::CadAdjust(AdjustParam::Angle), "90°", None),
        ] {
            f.update(|s, window, cx| s.begin_field(field, window, cx));
            for c in typed.chars() {
                let key = c.to_string().replace(' ', "space");
                f.cx.simulate_keystrokes(&key);
            }
            f.read(|s| assert_eq!(s.active_field.as_ref().unwrap().1, typed));
            f.cx.simulate_keystrokes("enter");
            f.read(|s| {
                assert!(s.active_field.is_none(), "{typed}: {}", s.status);
                if let Some(value) = value {
                    let now = s.field_numeric_value(field).unwrap();
                    assert!((now - value).abs() < 1e-3, "{typed}: {now}");
                }
            });
        }
        assert_eq!(params::parse(FeatureField::Angle, "90°"), Some(90.));
        assert_eq!(params::parse(FeatureField::Rotation(0), "-45°"), Some(-45.));
    }

    #[test]
    fn erasing_takes_whole_characters_and_accented_words() {
        let mut selected = false;
        for (before, after) in [
            // A woman technologist: two emoji and a joiner.
            ("Rig \u{1f469}\u{200d}\u{1f4bb}", "Rig "),
            ("Rig \u{1f1ef}\u{1f1f5}", "Rig "),
            // An accent written as its own code point, as Finder writes it.
            ("cafe\u{301}", "caf"),
        ] {
            let mut text = before.to_owned();
            assert!(erase(&mut text, &mut selected, Erase::Backspace));
            assert_eq!(text, after);
        }
        let mut text = "Le cafe\u{301}".to_owned();
        assert!(erase(&mut text, &mut selected, Erase::PreviousWord));
        assert_eq!(text, "Le ");
    }

    #[test]
    fn tab_skips_modifier_and_brush_fields_that_are_not_on_screen() {
        use crate::edit_tools::ModelField;
        use crate::sculpt::SculptField;
        use crate::ui::modifiers::ModParam;
        let ratio = Field::Model(ModelField::Modifier(0, ModParam::DecimateRatio));
        let angle = Field::Model(ModelField::Modifier(0, ModParam::DecimateAngle));
        for backwards in [false, true] {
            assert_eq!(next_field(ratio, backwards, |_| true), angle);
            assert_eq!(next_field(ratio, backwards, |f| f != angle), ratio);
        }
        let spacing = Field::Sculpt(SculptField::Spacing);
        let smooth = Field::Sculpt(SculptField::AutoSmooth);
        assert_eq!(next_field(spacing, false, |_| true), smooth);
        assert_eq!(
            next_field(spacing, false, |f| f != smooth),
            Field::Sculpt(SculptField::Radius)
        );
    }

    #[test]
    fn oversized_input_is_atomic_and_limits_are_utf8_bytes() {
        let mut text = "unchanged".to_owned();
        let mut selected = true;
        assert_eq!(
            insert(&mut text, &mut selected, &"é".repeat(65), EntryKind::Name),
            Err(InputError::TooLong)
        );
        assert_eq!(text, "unchanged");
        assert!(selected);
        assert_eq!(
            insert(&mut text, &mut selected, &"é".repeat(64), EntryKind::Name),
            Ok(true)
        );
        assert_eq!(text.len(), MAX_BYTES);
        assert_eq!(
            insert(&mut text, &mut selected, "a", EntryKind::Name),
            Err(InputError::TooLong)
        );
        assert_eq!(text.len(), MAX_BYTES);
    }

    #[test]
    fn empty_paste_preserves_text_and_whole_text_selection() {
        let mut text = "1/8in".to_owned();
        let mut selected = true;
        assert_eq!(
            insert(&mut text, &mut selected, "", EntryKind::Expression),
            Ok(false)
        );
        assert_eq!(text, "1/8in");
        assert!(selected);
    }

    #[test]
    fn deletion_respects_whole_selection_end_caret_and_unicode_boundaries() {
        let mut text = "pièce".to_owned();
        let mut selected = false;
        assert!(!erase(&mut text, &mut selected, Erase::Delete));
        assert!(erase(&mut text, &mut selected, Erase::Backspace));
        assert_eq!(text, "pièc");
        selected = true;
        assert!(erase(&mut text, &mut selected, Erase::Delete));
        assert!(text.is_empty());
        assert!(!selected);
        text = "1m + 25mm  ".into();
        erase(&mut text, &mut selected, Erase::PreviousWord);
        assert_eq!(text, "1m + ");
        erase(&mut text, &mut selected, Erase::ToStart);
        assert!(text.is_empty());
    }

    #[test]
    fn tab_cycles_transform_axes_and_skips_hidden_surface_controls() {
        assert_eq!(
            next_field(Field::Name, false, |_| true),
            Field::Translation(0)
        );
        assert_eq!(
            next_field(Field::Translation(2), false, |_| true),
            Field::Rotation(0)
        );
        assert_eq!(
            next_field(Field::Dimensions(2), false, |_| true),
            Field::Name
        );
        assert_eq!(
            next_field(Field::Name, true, |_| true),
            Field::Dimensions(2)
        );
        assert_eq!(
            next_field(Field::Roughness, false, |f| f != Field::Metallic),
            Field::Ior
        );
        assert_eq!(
            next_field(Field::Color(0), true, |f| f != Field::NormalStrength),
            Field::TextureOffset(1)
        );
        assert_eq!(
            next_field(Field::Exposure, false, |f| f == Field::Exposure),
            Field::Exposure
        );
    }
}
