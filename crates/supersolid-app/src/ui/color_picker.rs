//! Colour picker: a saturation and value square over a hue strip, with a hex
//! field, for any colour in the scene. It works in display sRGB, as colours
//! are seen and named, and stores scene-linear values. A drag applies live
//! and the whole drag is one undo step, as numeric scrubs are.
//!
//! A row shows a colour as a swatch with its hex value; clicking it opens the
//! picker beneath the row. Lights and the world reuse it through
//! [`ColorTarget`] with [`color_row`].
use super::components::*;
use super::tokens::*;
use crate::app::{Field, Studio};
use crate::props::Prop;
use crate::theme::Colors;
use crate::ui::InspectorTab;
use glam::Vec3;
use gpui::{prelude::*, *};
use std::cell::Cell;
use std::rc::Rc;
use supersolid_core::{Material, ObjectData, Scene};

/// A colour of a material.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MaterialColor {
    Base,
    Coat,
    Fuzz,
    Transmission,
    Subsurface,
    Emission,
}

impl MaterialColor {
    pub(crate) fn get(self, m: &Material) -> Vec3 {
        match self {
            MaterialColor::Base => m.base_color,
            MaterialColor::Coat => m.coat_color,
            MaterialColor::Fuzz => m.fuzz_color,
            MaterialColor::Transmission => m.transmission_color,
            MaterialColor::Subsurface => m.subsurface_color,
            MaterialColor::Emission => m.emission_color,
        }
    }

    fn slot(self, m: &mut Material) -> &mut Vec3 {
        match self {
            MaterialColor::Base => &mut m.base_color,
            MaterialColor::Coat => &mut m.coat_color,
            MaterialColor::Fuzz => &mut m.fuzz_color,
            MaterialColor::Transmission => &mut m.transmission_color,
            MaterialColor::Subsurface => &mut m.subsurface_color,
            MaterialColor::Emission => &mut m.emission_color,
        }
    }
}

/// A colour the picker can edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColorTarget {
    /// A colour of the selected object's material.
    Material(MaterialColor),
    /// The selected light's colour. Picking one clears its temperature.
    Light,
    /// The world's constant colour.
    World,
}

impl ColorTarget {
    /// The scene-linear colour, when the selection has it.
    pub(crate) fn get(self, s: &Studio) -> Option<Vec3> {
        self.read(&s.scene, s.selected, s.active_slot())
    }

    /// The colour of `selected`; material colours read material `slot`.
    pub(crate) fn read(self, scene: &Scene, selected: Option<u64>, slot: usize) -> Option<Vec3> {
        match self {
            ColorTarget::Material(color) => {
                let id = *scene.material_slots(selected?).get(slot)?;
                Some(color.get(&scene.material(id)?.material))
            }
            ColorTarget::Light => match &scene.object(selected?)?.data {
                ObjectData::Light { light } => Some(light.color),
                _ => None,
            },
            ColorTarget::World => Some(scene.world.color),
        }
    }

    /// Store a scene-linear colour, clamped to 0..1.
    pub(crate) fn write(
        self,
        scene: &mut Scene,
        selected: Option<u64>,
        slot: usize,
        linear: Vec3,
    ) -> Result<(), String> {
        let linear = linear.clamp(Vec3::ZERO, Vec3::ONE);
        match self {
            ColorTarget::Material(color) => {
                let object = selected.ok_or("Select an object first")?;
                let material = super::material_slots::slot_material_mut(scene, object, slot)
                    .ok_or("The selection has no material")?;
                *color.slot(material) = linear;
            }
            ColorTarget::Light => {
                let object = scene
                    .object_mut(selected.ok_or("Select a light first")?)
                    .ok_or("Select a light first")?;
                let ObjectData::Light { light } = &mut object.data else {
                    return Err("Select a light first".into());
                };
                light.color = linear;
                light.temperature = None;
            }
            ColorTarget::World => scene.world.color = linear,
        }
        Ok(())
    }

    fn tab(self) -> InspectorTab {
        match self {
            ColorTarget::Material(_) => InspectorTab::Material,
            ColorTarget::Light => InspectorTab::Object,
            ColorTarget::World => InspectorTab::Render,
        }
    }

    /// The animation channel of the whole colour.
    fn channel(self) -> Option<&'static str> {
        Some(match self {
            ColorTarget::Material(color) => match color {
                MaterialColor::Base => "material.base_color",
                MaterialColor::Coat => "material.coat_color",
                MaterialColor::Fuzz => "material.fuzz_color",
                MaterialColor::Transmission => "material.transmission_color",
                MaterialColor::Subsurface => "material.subsurface_color",
                MaterialColor::Emission => "material.emission_color",
            },
            ColorTarget::Light => "light.color",
            ColorTarget::World => return None,
        })
    }

    /// The hex field of this colour, which the picker keys as.
    pub(crate) fn field(self) -> Field {
        Field::Prop(Prop::Color(ColorProp::Hex(self)))
    }

    fn id(self) -> String {
        format!("{self:?}").to_lowercase().replace(['(', ')'], "-")
    }
}

/// The hex field of a colour, as a property (`Field::Prop(Prop::Color(..))`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorProp {
    Hex(ColorTarget),
}

impl ColorProp {
    fn target(self) -> ColorTarget {
        match self {
            ColorProp::Hex(target) => target,
        }
    }

    /// The display colour packed as 0xRRGGBB, which an f32 holds exactly.
    pub(crate) fn value(self, s: &Studio) -> Option<f32> {
        let linear = self.target().get(s)?;
        Some(pack(to_srgb(linear)) as f32)
    }

    pub(crate) fn format(self, value: f32) -> String {
        format!("#{:06X}", value.clamp(0., 16_777_215.) as u32)
    }

    pub(crate) fn parse(self, text: &str) -> Option<f32> {
        parse_hex(text).map(|srgb| pack(srgb) as f32)
    }

    pub(crate) fn apply(self, s: &mut Studio, value: f32) -> Result<(), String> {
        let srgb = unpack(value.clamp(0., 16_777_215.) as u32);
        let (selected, slot) = (s.selected, s.active_slot());
        self.target()
            .write(&mut s.scene, selected, slot, to_linear(srgb))?;
        s.panels.props.color.remember(srgb);
        Ok(())
    }

    pub(crate) fn scrub_step(self) -> (f32, usize) {
        (0., 0)
    }

    pub(crate) fn available(self, s: &Studio) -> bool {
        self.target().get(s).is_some()
    }

    /// Hex fields are reached by clicking; Tab stays on them.
    pub(crate) fn group(self) -> &'static [Field] {
        &[]
    }

    pub(crate) fn tab(self) -> InspectorTab {
        self.target().tab()
    }

    pub(crate) fn channel(self) -> Option<&'static str> {
        self.target().channel()
    }

    pub(crate) fn example(self) -> &'static str {
        "Enter a hex color, e.g. #3A7BD5 or #FFF"
    }

    pub(crate) fn hint(self) -> &'static str {
        crate::apply_hint!("Hex color, e.g. #E8A33D or E8A33D")
    }

    pub(crate) fn is_text(self) -> bool {
        true
    }

    pub(crate) fn text(self, s: &Studio) -> Option<String> {
        self.value(s).map(|value| self.format(value))
    }
}

// ---------------------------------------------------------------------------
// Colour arithmetic, in display sRGB unless named linear.

pub(crate) fn srgb_channel(linear: f32) -> f32 {
    let v = linear.clamp(0., 1.);
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1. / 2.4) - 0.055
    }
}

pub(crate) fn linear_channel(srgb: f32) -> f32 {
    let v = srgb.clamp(0., 1.);
    if v <= 0.040_45 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

pub(crate) fn to_srgb(linear: Vec3) -> Vec3 {
    Vec3::new(
        srgb_channel(linear.x),
        srgb_channel(linear.y),
        srgb_channel(linear.z),
    )
}

pub(crate) fn to_linear(srgb: Vec3) -> Vec3 {
    Vec3::new(
        linear_channel(srgb.x),
        linear_channel(srgb.y),
        linear_channel(srgb.z),
    )
}

/// sRGB to hue (degrees, 0..360), saturation and value (0..1).
pub(crate) fn rgb_to_hsv(rgb: Vec3) -> Vec3 {
    let max = rgb.max_element();
    let min = rgb.min_element();
    let delta = max - min;
    let hue = if delta <= 0. {
        0.
    } else if max == rgb.x {
        60. * ((rgb.y - rgb.z) / delta).rem_euclid(6.)
    } else if max == rgb.y {
        60. * ((rgb.z - rgb.x) / delta + 2.)
    } else {
        60. * ((rgb.x - rgb.y) / delta + 4.)
    };
    let saturation = if max <= 0. { 0. } else { delta / max };
    Vec3::new(hue, saturation, max)
}

pub(crate) fn hsv_to_rgb(hsv: Vec3) -> Vec3 {
    let hue = hsv.x.rem_euclid(360.) / 60.;
    let chroma = hsv.z * hsv.y;
    let x = chroma * (1. - (hue.rem_euclid(2.) - 1.).abs());
    let (r, g, b) = match hue as u32 {
        0 => (chroma, x, 0.),
        1 => (x, chroma, 0.),
        2 => (0., chroma, x),
        3 => (0., x, chroma),
        4 => (x, 0., chroma),
        _ => (chroma, 0., x),
    };
    let m = hsv.z - chroma;
    Vec3::new(r + m, g + m, b + m)
}

pub(crate) fn pack(srgb: Vec3) -> u32 {
    let channel = |v: f32| (v.clamp(0., 1.) * 255.).round() as u32;
    channel(srgb.x) << 16 | channel(srgb.y) << 8 | channel(srgb.z)
}

pub(crate) fn unpack(rgb: u32) -> Vec3 {
    let channel = |shift: u32| ((rgb >> shift) & 0xff) as f32 / 255.;
    Vec3::new(channel(16), channel(8), channel(0))
}

/// `#RRGGBB`, `RRGGBB`, `#RGB` or `RGB`, any case.
pub(crate) fn parse_hex(text: &str) -> Option<Vec3> {
    let digits = text.trim().trim_start_matches('#');
    if !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(digits, 16).ok()?;
    match digits.len() {
        6 => Some(unpack(value)),
        3 => {
            let expand = |nibble: u32| (nibble & 0xf) * 0x11;
            Some(unpack(
                expand(value >> 8) << 16 | expand(value >> 4) << 8 | expand(value),
            ))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Picker state and interaction.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Square,
    Hue,
}

struct PickerDrag {
    target: ColorTarget,
    part: Part,
    before: Box<Scene>,
}

/// Picker state that is not saved: which colour is open, the hue a grey
/// keeps while it is edited, the drag in progress and recent colours.
#[derive(Default)]
pub(crate) struct ColorPickerUi {
    open: Option<ColorTarget>,
    /// The display colour last set from the picker and the hue, saturation
    /// and value it came from, so a grey or black keeps its hue.
    hsv: Option<(u32, Vec3)>,
    drag: Option<PickerDrag>,
    recent: Vec<u32>,
    square: Rc<Cell<Bounds<Pixels>>>,
    hue: Rc<Cell<Bounds<Pixels>>>,
}

const RECENT: usize = 6;

impl ColorPickerUi {
    /// Close the picker with the document its colour belongs to.
    pub(crate) fn forget_document(&mut self) {
        self.open = None;
        self.hsv = None;
        self.drag = None;
    }

    pub(crate) fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub(crate) fn is_open(&self, target: ColorTarget) -> bool {
        self.open == Some(target)
    }

    pub(crate) fn toggle(&mut self, target: ColorTarget) {
        self.open = if self.open == Some(target) {
            None
        } else {
            Some(target)
        };
        self.hsv = None;
    }

    /// Hue, saturation and value of `srgb`, keeping the remembered hue (and
    /// saturation, for black) when the colour itself no longer carries it.
    fn hsv_of(&self, srgb: Vec3) -> Vec3 {
        if let Some((packed, hsv)) = self.hsv
            && packed == pack(srgb)
        {
            return hsv;
        }
        rgb_to_hsv(srgb)
    }

    fn remember(&mut self, srgb: Vec3) {
        let packed = pack(srgb);
        self.recent.retain(|recent| *recent != packed);
        self.recent.insert(0, packed);
        self.recent.truncate(RECENT);
    }
}

impl Studio {
    fn begin_color_drag(
        &mut self,
        target: ColorTarget,
        part: Part,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if self.active_field.is_some() {
            self.commit_field(cx);
            if self.active_field.is_some() {
                return;
            }
        }
        if target.get(self).is_none() {
            return;
        }
        self.end_live_tool(cx);
        // Playback would write an animated colour back at its next frame.
        if target != ColorTarget::World {
            self.stop_playback();
        }
        self.panels.props.color.drag = Some(PickerDrag {
            target,
            part,
            before: Box::new(self.scene.clone()),
        });
        self.move_color_drag(position, cx);
    }

    fn move_color_drag(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let ui = &self.panels.props.color;
        let Some(drag) = &ui.drag else {
            return;
        };
        let (target, part) = (drag.target, drag.part);
        let Some(linear) = target.get(self) else {
            return;
        };
        let mut hsv = ui.hsv_of(to_srgb(linear));
        let bounds = match part {
            Part::Square => ui.square.get(),
            Part::Hue => ui.hue.get(),
        };
        let fraction = |offset: Pixels, extent: Pixels| {
            let extent = f32::from(extent);
            if extent <= 0. {
                0.
            } else {
                (f32::from(offset) / extent).clamp(0., 1.)
            }
        };
        let x = fraction(position.x - bounds.left(), bounds.size.width);
        let y = fraction(position.y - bounds.top(), bounds.size.height);
        match part {
            Part::Square => {
                hsv.y = x;
                hsv.z = 1. - y;
            }
            // The right end is red again; stop just short of it so the hue
            // the handle shows is the hue that was picked.
            Part::Hue => hsv.x = (x * 360.).min(359.9),
        }
        let srgb = hsv_to_rgb(hsv);
        let (selected, slot) = (self.selected, self.active_slot());
        if target
            .write(&mut self.scene, selected, slot, to_linear(srgb))
            .is_ok()
        {
            self.panels.props.color.hsv = Some((pack(srgb), hsv));
            self.restore_render_preferences();
            self.invalidate_look(cx);
        }
        cx.notify();
    }

    /// End a picker drag, recording it as one undo step.
    fn finish_color_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.panels.props.color.drag.take() else {
            return;
        };
        if *drag.before != self.scene {
            self.history.checkpoint(&drag.before);
            self.mark_edited();
            self.status = "Color updated".into();
            if let Some(linear) = drag.target.get(self) {
                self.panels.props.color.remember(to_srgb(linear));
            }
            self.after_field_commit(drag.target.field());
        }
        cx.notify();
    }

    /// Set a colour from a recent swatch, as one undo step.
    fn pick_recent(&mut self, target: ColorTarget, packed: u32, cx: &mut Context<Self>) {
        let (selected, slot) = (self.selected, self.active_slot());
        let srgb = unpack(packed);
        self.panels.props.color.hsv = None;
        let before = target.get(self);
        self.edit_scene(
            |scene| {
                target.write(scene, selected, slot, to_linear(srgb))?;
                Ok(format!(
                    "Color {}",
                    ColorProp::Hex(target).format(packed as f32)
                ))
            },
            cx,
        );
        if target.get(self) != before {
            self.after_field_commit(target.field());
        }
    }
}

// ---------------------------------------------------------------------------
// Elements.

/// A labelled colour swatch that opens the picker beneath it.
pub(crate) fn color_row(
    t: Colors,
    s: &Studio,
    label: &'static str,
    target: ColorTarget,
    cx: &mut Context<Studio>,
) -> Option<Div> {
    let linear = target.get(s)?;
    let srgb = to_srgb(linear);
    let open = s.panels.props.color.is_open(target);
    let hex = ColorProp::Hex(target).format(pack(srgb) as f32);
    // The same well as every value field: a swatch chip at the leading
    // edge, then the hex in body ink, so the value reads on any colour.
    let swatch = row()
        .id(SharedString::from(format!("color-{}", target.id())))
        .flex_1()
        .min_w(px(0.))
        .h(px(H_SM))
        .pl(px(3.))
        .pr(px(SP_2))
        .gap(px(SP_2))
        .rounded(px(R_SM))
        .cursor_pointer()
        .bg(rgb(t.field))
        .hover(move |d| d.bg(rgb(t.field_hover)))
        .border_1()
        .border_color(if open {
            Hsla::from(rgb(t.focus))
        } else {
            field_edge(t)
        })
        .child(
            div()
                .w(px(28.))
                .h(px(H_SM - 8.))
                .flex_shrink_0()
                .rounded(px(R_XS))
                .bg(rgb(pack(srgb)))
                .border_1()
                .border_color(tint(0x000000, if t.dark { 0.35 } else { 0.18 })),
        )
        .child(spacer())
        .child(
            div()
                .tabular()
                .text_size(px(TEXT_MD))
                .text_color(rgb(t.text))
                .child(hex),
        )
        .tooltip(tip(
            t,
            if open {
                "Close the color picker"
            } else {
                "Pick a color"
            },
            None,
        ))
        .on_click(cx.listener(move |s, _, _, cx| {
            cx.stop_propagation();
            s.panels.props.color.toggle(target);
            cx.notify();
        }));
    Some(
        col()
            .child(
                property_row(
                    t,
                    label,
                    super::timeline_dock::decorate_field(swatch, t, s, target.field(), open),
                )
                .children(super::timeline_dock::key_toggle(
                    t,
                    s,
                    target.field(),
                    cx,
                )),
            )
            .when(open, |d| d.child(picker(t, s, target, srgb, cx))),
    )
}

/// Six hue segments, each a two-stop gradient, make the full hue circle.
fn hue_strip(height: f32) -> Div {
    row().size_full().children((0..6).map(move |segment| {
        let from = hsv_to_rgb(Vec3::new(segment as f32 * 60., 1., 1.));
        let to = hsv_to_rgb(Vec3::new((segment + 1) as f32 * 60., 1., 1.));
        div()
            .flex_1()
            .h_full()
            .when(segment == 0, |d| d.rounded_l(px(height * 0.5)))
            .when(segment == 5, |d| d.rounded_r(px(height * 0.5)))
            .bg(linear_gradient(
                90.,
                linear_color_stop(rgb(pack(from)), 0.),
                linear_color_stop(rgb(pack(to)), 1.),
            ))
    }))
}

fn handle(t: Colors, fill: u32, size: f32) -> Div {
    div()
        .absolute()
        .size(px(size))
        .rounded_full()
        .bg(rgb(fill))
        .border_2()
        .border_color(rgb(0xffffff))
        .shadow(vec![BoxShadow {
            color: hsla(0., 0., 0., if t.dark { 0.6 } else { 0.35 }),
            offset: point(px(0.), px(0.)),
            blur_radius: px(2.),
            spread_radius: px(0.5),
            inset: false,
        }])
}

/// Records the laid-out bounds of the element it fills, and while a drag is
/// in progress captures pointer motion window-wide, so fast drags and
/// releases outside the picker still land.
fn bounds_and_capture(
    cell: Rc<Cell<Bounds<Pixels>>>,
    dragging: bool,
    cx: &mut Context<Studio>,
) -> impl IntoElement {
    let on_move = cx.listener(|s, event: &MouseMoveEvent, _, cx| {
        if event.pressed_button == Some(MouseButton::Left) {
            s.move_color_drag(event.position, cx);
        } else {
            s.finish_color_drag(cx);
        }
    });
    let on_up = cx.listener(|s, _: &MouseUpEvent, _, cx| s.finish_color_drag(cx));
    canvas(
        move |bounds, _, _| cell.set(bounds),
        move |_, _, window, _| {
            if !dragging {
                return;
            }
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture {
                    on_move(event, window, cx);
                }
            });
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture {
                    on_up(event, window, cx);
                }
            });
        },
    )
    .absolute()
    .size_full()
}

const SQUARE_H: f32 = 128.;
const HUE_H: f32 = 12.;
const HANDLE: f32 = 14.;

fn picker(t: Colors, s: &Studio, target: ColorTarget, srgb: Vec3, cx: &mut Context<Studio>) -> Div {
    let ui = &s.panels.props.color;
    let hsv = ui.hsv_of(srgb);
    let pure = pack(hsv_to_rgb(Vec3::new(hsv.x, 1., 1.)));
    let dragging = ui.drag.as_ref().is_some_and(|drag| drag.target == target);
    let square = div()
        .id(SharedString::from(format!("picker-square-{}", target.id())))
        .relative()
        .w_full()
        .h(px(SQUARE_H))
        .rounded(px(R_SM))
        .cursor_crosshair()
        .bg(linear_gradient(
            90.,
            linear_color_stop(rgb(0xffffff), 0.),
            linear_color_stop(rgb(pure), 1.),
        ))
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded(px(R_SM))
                .bg(linear_gradient(
                    180.,
                    linear_color_stop(hsla(0., 0., 0., 0.), 0.),
                    linear_color_stop(hsla(0., 0., 0., 1.), 1.),
                )),
        )
        .child(bounds_and_capture(ui.square.clone(), dragging, cx))
        .child(
            handle(t, pack(srgb), HANDLE)
                .left(relative(hsv.y))
                .top(relative(1. - hsv.z))
                .ml(px(-HANDLE * 0.5))
                .mt(px(-HANDLE * 0.5)),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |s, event: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                s.begin_color_drag(target, Part::Square, event.position, cx);
            }),
        );
    let hue = div()
        .id(SharedString::from(format!("picker-hue-{}", target.id())))
        .relative()
        .w_full()
        .h(px(HUE_H))
        .cursor_pointer()
        .child(hue_strip(HUE_H))
        .child(bounds_and_capture(ui.hue.clone(), dragging, cx))
        .child(
            handle(t, pure, HANDLE)
                .left(relative(hsv.x / 360.))
                .top(px((HUE_H - HANDLE) * 0.5))
                .ml(px(-HANDLE * 0.5)),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |s, event: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                s.begin_color_drag(target, Part::Hue, event.position, cx);
            }),
        );
    let hex = numeric_field(
        t,
        s,
        SharedString::from(format!("picker-hex-{}", target.id())),
        Field::Prop(Prop::Color(ColorProp::Hex(target))),
        FieldMark::None,
        "Hex color",
        cx,
    )
    .w(px(86.))
    .flex_shrink_0();
    let current = pack(srgb);
    let recent = row().gap(px(SP_1)).children(
        ui.recent
            .iter()
            .copied()
            .filter(|packed| *packed != current)
            .take(5)
            .enumerate()
            .map(|(index, packed)| {
                div()
                    .id(SharedString::from(format!(
                        "picker-recent-{}-{index}",
                        target.id()
                    )))
                    .size(px(16.))
                    .rounded(px(R_XS))
                    .cursor_pointer()
                    .bg(rgb(packed))
                    .border_1()
                    .border_color(rgb(t.border))
                    .tooltip(tip(t, format!("#{packed:06X}"), None))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        cx.stop_propagation();
                        s.pick_recent(target, packed, cx);
                    }))
            }),
    );
    col()
        .gap(px(SP_2))
        .pt(px(SP_1))
        .pb(px(SP_2))
        .child(square)
        .child(div().px(px(HANDLE * 0.5 - 2.)).child(hue))
        .child(row().gap(px(SP_2)).child(hex).child(spacer()).child(recent))
}

#[cfg(test)]
mod tests {
    use super::{
        ColorTarget, MaterialColor, Part, hsv_to_rgb, pack, parse_hex, rgb_to_hsv, to_linear,
        to_srgb, unpack,
    };
    use crate::anim::AnimCommand;
    use crate::app::Command;
    use crate::testing::TestStudio;
    use glam::Vec3;
    use supersolid_core::{Primitive, Scene};

    #[test]
    fn dragging_a_colour_that_can_be_animated_pauses_playback() {
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Cube);
        let mut test = TestStudio::open(scene);
        test.update(|s, w, cx| {
            s.select_objects([id].into(), Some(id));
            s.execute(Command::Anim(AnimCommand::TogglePlay), w, cx);
            for (target, playing) in [
                (ColorTarget::World, true),
                (ColorTarget::Material(MaterialColor::Base), false),
            ] {
                s.begin_color_drag(
                    target,
                    Part::Hue,
                    gpui::point(gpui::px(0.), gpui::px(0.)),
                    cx,
                );
                assert!(s.panels.props.color.drag.is_some());
                assert_eq!(s.is_playing(), playing);
            }
        });
    }

    #[test]
    fn hsv_round_trips_through_rgb() {
        for packed in [
            0xff0000, 0x00ff00, 0x0000ff, 0xe8a33d, 0x3d8be8, 0x7f7f7f, 0x000000, 0xffffff,
        ] {
            let rgb = unpack(packed);
            assert_eq!(pack(hsv_to_rgb(rgb_to_hsv(rgb))), packed, "{packed:06x}");
        }
        let orange = rgb_to_hsv(unpack(0xff8000));
        assert!((orange.x - 30.1).abs() < 0.2 && orange.y == 1. && orange.z == 1.);
    }

    #[test]
    fn hex_parses_long_short_and_hashless_forms() {
        assert_eq!(parse_hex("#E8A33D").map(pack), Some(0xe8a33d));
        assert_eq!(parse_hex("e8a33d").map(pack), Some(0xe8a33d));
        assert_eq!(parse_hex("#fa0").map(pack), Some(0xffaa00));
        assert_eq!(parse_hex("#12345"), None);
        assert_eq!(parse_hex("zzzzzz"), None);
        assert_eq!(
            super::ColorProp::Hex(super::ColorTarget::World).format(0xe8a33d as f32),
            "#E8A33D"
        );
    }

    #[test]
    fn display_colours_survive_the_linear_round_trip() {
        for packed in [0x000000, 0x010203, 0x808080, 0xe8a33d, 0xffffff] {
            assert_eq!(pack(to_srgb(to_linear(unpack(packed)))), packed);
        }
        // Middle grey in display space is about 21.4% linear.
        assert!((to_linear(Vec3::splat(0.5)).x - 0.214_04).abs() < 1e-4);
    }
}
