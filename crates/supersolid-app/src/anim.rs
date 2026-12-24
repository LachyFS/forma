//! Keyframe animation in the editor: the playhead and playback, keying from
//! the viewport and the inspector, auto keying, and the keyed state of
//! inspector fields. Curves and evaluation live in
//! `supersolid_core::animation`; the timeline strip in `ui::timeline_dock`.
//!
//! Evaluation writes animated values into the scene (see the core module),
//! so the viewport, picking and every inspector read the scene at the
//! playhead with no extra plumbing. Moving the playhead re-evaluates and is
//! not an undo step; keys and the frame range are part of the document.
#[cfg(test)]
mod studio_tests;

use crate::app::{Command, EditMode, Field, Studio, Tool, TransformDrag};
use crate::cad::CadCommand;
use crate::platform::Instant;
use crate::props::Prop;
use crate::ui::format::plural;
use crate::ui::timeline_dock::{TimelineDockState, component_stem};
use gpui::{Bounds, Context, KeyDownEvent, Pixels, Point, Window};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;
use supersolid_core::animation::{self, Animation, EasePreset, HandleType, KeyOptions};
use supersolid_core::{Scene, Transform};

/// Editor commands for animation (palette, buttons and shortcuts).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AnimCommand {
    TogglePlay,
    /// Step the playhead by whole frames.
    Step(i32),
    JumpStart,
    JumpEnd,
    NextKey,
    PreviousKey,
    ToggleTimeline,
    ToggleAutokey,
    /// Key location, rotation and scale of the selected objects.
    InsertKey,
    /// Delete the selected objects' keys at the playhead.
    DeleteKey,
    /// Remove every key of the selected objects.
    ClearKeys,
    /// Interpolation of the selected keys.
    Ease(EasePreset),
    Handles(HandleType),
}

impl AnimCommand {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::TogglePlay => "Play / pause animation",
            Self::Step(step) if step < 0 => "Previous frame",
            Self::Step(_) => "Next frame",
            Self::JumpStart => "Jump to start frame",
            Self::JumpEnd => "Jump to end frame",
            Self::NextKey => "Jump to next key",
            Self::PreviousKey => "Jump to previous key",
            Self::ToggleTimeline => "Show / hide the timeline",
            Self::ToggleAutokey => "Auto keying (record edits as keys)",
            Self::InsertKey => "Insert keys: location, rotation, scale",
            Self::DeleteKey => "Delete keys at the playhead",
            Self::ClearKeys => "Clear all keys of the selection",
            Self::Ease(EasePreset::Smooth) => "Key interpolation: Smooth (Bezier)",
            Self::Ease(EasePreset::Linear) => "Key interpolation: Linear",
            Self::Ease(EasePreset::Constant) => "Key interpolation: Constant (step)",
            Self::Ease(EasePreset::EaseIn) => "Key interpolation: Ease in",
            Self::Ease(EasePreset::EaseOut) => "Key interpolation: Ease out",
            Self::Ease(EasePreset::EaseInOut) => "Key interpolation: Ease in out",
            Self::Ease(EasePreset::Back) => "Key interpolation: Back (overshoot)",
            Self::Ease(EasePreset::Bounce) => "Key interpolation: Bounce",
            Self::Ease(EasePreset::Elastic) => "Key interpolation: Elastic",
            Self::Handles(HandleType::AutoClamped) => "Key handles: Auto clamped",
            Self::Handles(HandleType::Auto) => "Key handles: Auto",
            Self::Handles(HandleType::Vector) => "Key handles: Vector",
            Self::Handles(HandleType::Aligned) => "Key handles: Aligned",
            Self::Handles(HandleType::Free) => "Key handles: Free",
        }
    }

    pub(crate) fn shortcut(self) -> &'static str {
        match self {
            Self::TogglePlay => "⇧ Space",
            Self::Step(step) if step < 0 => "←",
            Self::Step(_) => "→",
            Self::JumpStart => "⇧ ←",
            Self::JumpEnd => "⇧ →",
            Self::NextKey => "↑",
            Self::PreviousKey => "↓",
            Self::ToggleTimeline => crate::platform_shortcut("⌥ T", "Alt+T"),
            Self::InsertKey => "I",
            Self::DeleteKey => crate::platform_shortcut("⌥ I", "Alt+I"),
            Self::Ease(_) | Self::Handles(_) => "T",
            Self::ToggleAutokey | Self::ClearKeys => "",
        }
    }
}

/// Palette rows for animation, in the order the palette lists them.
pub(crate) fn palette_commands() -> impl Iterator<Item = (&'static str, &'static str, Command)> {
    [
        AnimCommand::TogglePlay,
        AnimCommand::InsertKey,
        AnimCommand::DeleteKey,
        AnimCommand::ToggleAutokey,
        AnimCommand::ToggleTimeline,
        AnimCommand::JumpStart,
        AnimCommand::JumpEnd,
        AnimCommand::PreviousKey,
        AnimCommand::NextKey,
        AnimCommand::Ease(EasePreset::Smooth),
        AnimCommand::Ease(EasePreset::Linear),
        AnimCommand::Ease(EasePreset::Constant),
        AnimCommand::Ease(EasePreset::EaseInOut),
        AnimCommand::Ease(EasePreset::Bounce),
        AnimCommand::ClearKeys,
    ]
    .into_iter()
    .map(|command| (command.label(), command.shortcut(), Command::Anim(command)))
}

struct Playback {
    /// When `from` was shown: the first display frame after Play.
    started: Option<Instant>,
    from: f32,
}

type FieldBounds = Rc<RefCell<Vec<(Field, Bounds<Pixels>)>>>;

/// Animation state of the editor window.
#[derive(Default)]
pub(crate) struct AnimState {
    /// The user's choice; `None` shows the timeline whenever the scene has keys.
    shown: Option<bool>,
    /// The timeline stays up in this document though it may have no keys.
    kept: bool,
    /// Auto keying: edits at the playhead add keys.
    pub autokey: bool,
    playback: Option<Playback>,
    playback_id: u64,
    /// Where the last paint put each value field, to find the one under the
    /// pointer when `I` is pressed. Hover callbacks cannot tell: GPUI ends a
    /// hover at the first key press, and a field that goes away never
    /// reports its end.
    pub fields: FieldBounds,
    pub dock: TimelineDockState,
}

impl AnimState {
    fn field_at(&self, position: Point<Pixels>) -> Option<Field> {
        self.fields
            .borrow()
            .iter()
            .rev()
            .find(|(_, bounds)| bounds.contains(&position))
            .map(|(field, _)| *field)
    }
}

/// The playback range as typed in the timeline's header. Its handles on the
/// ruler reach only the frames in view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangeProp {
    Start,
    End,
}

impl RangeProp {
    pub(crate) fn value(self, s: &Studio) -> Option<f32> {
        let animation = &s.scene.animation;
        Some(match self {
            Self::Start => animation.frame_start,
            Self::End => animation.frame_end,
        } as f32)
    }

    pub(crate) fn format(self, value: f32) -> String {
        crate::props::with_unit(value.round(), 0, "")
    }

    pub(crate) fn parse(self, text: &str) -> Option<f32> {
        crate::transform::numeric_value(text)
    }

    pub(crate) fn apply(self, s: &mut Studio, value: f32) -> Result<(), String> {
        self.set(&mut s.scene.animation, value)
    }

    fn set(self, animation: &mut Animation, value: f32) -> Result<(), String> {
        let frame = value
            .round()
            .clamp(-animation::MAX_FRAME, animation::MAX_FRAME) as i32;
        match self {
            Self::Start if frame > animation.frame_end => Err(format!(
                "The start must not come after the end, frame {}",
                animation.frame_end
            )),
            Self::End if frame < animation.frame_start => Err(format!(
                "The end must not come before the start, frame {}",
                animation.frame_start
            )),
            Self::Start => {
                animation.frame_start = frame;
                Ok(())
            }
            Self::End => {
                animation.frame_end = frame;
                Ok(())
            }
        }
    }

    pub(crate) fn scrub_step(self) -> (f32, usize) {
        (0.25, 0)
    }

    pub(crate) fn available(self, s: &Studio) -> bool {
        s.timeline_visible()
    }

    pub(crate) fn group(self) -> &'static [Field] {
        &[
            Field::Prop(Prop::Range(RangeProp::Start)),
            Field::Prop(Prop::Range(RangeProp::End)),
        ]
    }

    pub(crate) fn hint(self) -> &'static str {
        match self {
            Self::Start => crate::apply_hint!("First frame of playback"),
            Self::End => crate::apply_hint!("Last frame of playback"),
        }
    }
}

/// How an inspector field relates to its keys at the playhead. A field that
/// shows several channels is in the last state any of them is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum KeyState {
    /// Animated, with no key on this frame.
    Animated,
    /// A key sits on this frame.
    Keyed,
    /// Edited away from what the keys give here; the edit is lost when the
    /// frame changes unless it is keyed.
    Changed,
}

/// The animation channels behind an inspector field: the whole vector for
/// axis fields (keying one axis keys all three, as in Blender).
pub(crate) fn field_group(field: Field) -> Option<&'static str> {
    Some(match field {
        Field::Translation(_) => "transform.translation",
        Field::Rotation(_) => "transform.rotation",
        Field::Scale(_) | Field::Dimensions(_) => "transform.scale",
        Field::Color(_) => "material.base_color",
        Field::Roughness => "material.specular_roughness",
        Field::Ior => "material.specular_ior",
        Field::Metallic => "material.base_metalness",
        Field::NormalStrength => "material.normal_strength",
        Field::Emission => "material.emission_luminance",
        Field::TextureScale(_) => "material.texture_scale",
        Field::TextureOffset(_) => "material.texture_offset",
        Field::Prop(prop) => return prop.channel(),
        _ => return None,
    })
}

/// The channels a field displays: one, or all three of a colour's hex field
/// or of the colour a temperature stands for.
pub(crate) fn field_channels(field: Field) -> Vec<String> {
    use crate::props::Prop;
    use crate::ui::light_inspector::LightProp;
    if let Field::Prop(Prop::Color(_) | Prop::Light(LightProp::Temperature)) = field {
        return field_group(field)
            .into_iter()
            .flat_map(|group| ["r", "g", "b"].map(|channel| format!("{group}.{channel}")))
            .collect();
    }
    field_channel(field).into_iter().collect()
}

/// The one channel a field displays.
fn field_channel(field: Field) -> Option<String> {
    let group = field_group(field)?;
    let axis = |index: usize, color: bool| {
        let names = if color {
            ["r", "g", "b"]
        } else {
            ["x", "y", "z"]
        };
        format!("{group}.{}", names[index.min(2)])
    };
    Some(match field {
        Field::Translation(a)
        | Field::Rotation(a)
        | Field::Scale(a)
        | Field::Dimensions(a)
        | Field::TextureScale(a)
        | Field::TextureOffset(a) => axis(a, false),
        Field::Color(a) => axis(a, true),
        _ => group.to_owned(),
    })
}

/// Readable name of a channel path: `Location X`, `Base color R`.
pub(crate) fn channel_label(path: &str) -> String {
    let (stem, component) = match path.rsplit_once('.') {
        Some((stem, last)) if matches!(last, "x" | "y" | "z" | "w" | "r" | "g" | "b" | "a") => {
            (stem, Some(last.to_uppercase()))
        }
        _ => (path, None),
    };
    let field = stem.rsplit('.').next().unwrap_or(stem);
    let name = match field {
        "translation" => "Location".to_owned(),
        "rotation" => "Rotation".to_owned(),
        "scale" => "Scale".to_owned(),
        "visible" => "Visible".to_owned(),
        other => {
            let mut words = other.replace('_', " ");
            if let Some(first) = words.get(0..1) {
                let upper = first.to_uppercase();
                words.replace_range(0..1, &upper);
            }
            words
        }
    };
    match component {
        Some(component) => format!("{name} {component}"),
        None => name,
    }
}

/// Whether a value was edited away from its curve. Whole turns count: a
/// rotation of 360 degrees over a curve at 0 is a turn still to key.
fn differs(value: f32, expected: f32) -> bool {
    (value - expected).abs() > 1.0e-4 * expected.abs().max(1.0)
}

/// The transform groups a finished drag changed. The group the tool edits
/// counts at any difference. The others are recomputed through matrices, and
/// count only beyond the rounding that leaves, so that recording a turn does
/// not key a location that never moved.
fn changed_groups(tool: Tool, now: Transform, then: Transform) -> Vec<&'static str> {
    [
        (
            Tool::Move,
            now.translation,
            then.translation,
            "transform.translation",
        ),
        (
            Tool::Rotate,
            now.rotation,
            then.rotation,
            "transform.rotation",
        ),
        (Tool::Scale, now.scale, then.scale, "transform.scale"),
    ]
    .into_iter()
    .filter(|(edits, now, then, _)| {
        let rounding = if *edits == tool {
            0.
        } else {
            1.0e-5 * then.abs().max_element().max(1.)
        };
        (*now - *then).abs().max_element() > rounding
    })
    .map(|(_, _, _, group)| group)
    .collect()
}

/// The frame to show `elapsed` after `from`, looping over the range. Half a
/// display refresh is added before rounding down: a clip at the display's
/// own rate changes frame just as the display does, where the least jitter
/// would show one frame twice and skip the next.
fn playback_frame(
    animation: &Animation,
    from: f32,
    elapsed: Duration,
    refresh: Option<Duration>,
) -> f32 {
    let refresh = refresh.unwrap_or(Duration::from_secs(1) / 60);
    let seconds = (elapsed + refresh / 2).as_secs_f64();
    let start = animation.frame_start as f32;
    let length = (animation.frame_end - animation.frame_start + 1).max(1) as f32;
    let passed = (seconds * f64::from(animation.fps)).floor() as f32;
    start + (from - start + passed).rem_euclid(length)
}

const NOT_THE_FIRST_SLOT: &str = "Not keyed · Only the first material slot can be animated";

impl Studio {
    /// Whether the timeline strip shows: the user's choice, else whenever
    /// the scene has keys or has had them.
    pub(crate) fn timeline_visible(&self) -> bool {
        self.anim
            .shown
            .unwrap_or_else(|| self.anim.kept || self.scene.animation.has_keys())
    }

    pub(crate) fn is_playing(&self) -> bool {
        self.anim.playback.is_some()
    }

    /// Move the playhead and evaluate the scene there.
    pub(crate) fn go_to_frame(&mut self, frame: f32, cx: &mut Context<Self>) {
        if !frame.is_finite() {
            return;
        }
        let frame = frame.clamp(-animation::MAX_FRAME, animation::MAX_FRAME);
        if frame == self.scene.animation.frame {
            return;
        }
        let report = animation::set_frame(&mut self.scene, frame);
        if let Some(warning) = report.warnings.first() {
            self.status = warning.clone();
        }
        // The playhead is saved with the document. Playing it back is no
        // edit though: nobody put it there.
        if !self.is_playing() {
            self.mark_edited();
        }
        self.invalidate(true, cx);
    }

    /// Evaluate the curves that changed since `before` at the playhead.
    pub(crate) fn reevaluate(&mut self, before: &Animation, cx: &mut Context<Self>) {
        animation::apply_changed(&mut self.scene, before);
        // A strip that went with its last key would leave the next Delete to
        // the viewport under it, and the object there.
        self.anim.kept |= before.has_keys() && !self.scene.animation.has_keys();
        self.invalidate(true, cx);
    }

    pub(crate) fn stop_playback(&mut self) {
        self.anim.playback = None;
        self.anim.playback_id += 1;
    }

    /// Forget what belonged to the document being replaced: playback would
    /// carry on in the new one, and recording would key its first edits.
    pub(crate) fn reset_animation_state(&mut self) {
        self.stop_playback();
        self.anim.autokey = false;
        self.anim.kept = false;
        self.anim.dock.forget_document();
    }

    /// Pause before `field` is edited where playback would undo the edit:
    /// its next frame writes the curve's value back, and while recording a
    /// drag would leave a key on every frame it lasted.
    pub(crate) fn pause_to_edit(&mut self, field: Field) {
        let recorded = self.anim.autokey && field_group(field).is_some();
        if recorded || self.field_key_state(field).is_some() {
            self.stop_playback();
        }
    }

    /// The values of material `id` that curves drive, in the curves' order. An
    /// object's material curves write to the material in its first slot.
    pub(crate) fn keyed_material_values(&self, id: u64) -> Vec<f32> {
        let animation = &self.scene.animation;
        animation
            .actions
            .iter()
            .filter(|action| self.scene.material_slots(action.object).first() == Some(&id))
            .flat_map(|action| {
                action
                    .curves
                    .iter()
                    .filter(|curve| !curve.muted && !curve.keys.is_empty())
                    .filter(|curve| curve.path.starts_with("material."))
                    .filter_map(|curve| {
                        animation::channel_value(&self.scene, action.object, &curve.path).ok()
                    })
            })
            .collect()
    }

    /// Pause for a file command. Every frame of playback counts as a change
    /// to the scene, and a file dialog's answer or a loaded project is
    /// refused once the scene has changed since the command.
    pub(crate) fn anim_before_command(&mut self, command: Command) {
        if matches!(
            command,
            Command::New
                | Command::Open
                | Command::Save
                | Command::SaveAs
                | Command::ImportObj
                | Command::ImportStl
                | Command::ImportGltf
                | Command::ExportObj
                | Command::ExportStl
                | Command::ExportGltf
                | Command::ExportImage
                | Command::Cad(CadCommand::ImportStep | CadCommand::ExportStep)
        ) {
            self.stop_playback();
        }
    }

    fn toggle_play(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.anim.playback.take().is_some() {
            self.anim.playback_id += 1;
            self.status = format!("Paused at frame {}", self.scene.animation.frame);
            cx.notify();
            return;
        }
        let animation = &self.scene.animation;
        let (start, end) = (animation.frame_start as f32, animation.frame_end as f32);
        let mut from = animation.frame.floor();
        if from < start || from >= end {
            from = start;
        }
        self.anim.playback_id += 1;
        self.anim.playback = Some(Playback {
            started: None,
            from,
        });
        self.go_to_frame(from, cx);
        self.status = "Playing · Space to pause".into();
        self.schedule_playback(self.anim.playback_id, window, cx);
        cx.notify();
    }

    /// Advance playback at the next display frame, and at every one after it
    /// while it runs. Display frames without a new animation frame repaint
    /// nothing.
    fn schedule_playback(&self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        cx.on_next_frame(window, move |s, window, cx| {
            if s.playback_tick(id, window.refresh_interval(cx), cx) {
                s.schedule_playback(id, window, cx);
            }
        });
    }

    /// Advance playback to the frame the clock has reached, looping over the
    /// range. Frames the viewport cannot keep up with are skipped.
    fn playback_tick(
        &mut self,
        id: u64,
        refresh: Option<Duration>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.anim.playback_id != id {
            return false;
        }
        let Some(playback) = &mut self.anim.playback else {
            return false;
        };
        let now = Instant::now();
        let started = *playback.started.get_or_insert(now);
        let frame = playback_frame(&self.scene.animation, playback.from, now - started, refresh);
        self.go_to_frame(frame, cx);
        true
    }

    fn step_to(&mut self, frame: f32, cx: &mut Context<Self>) {
        self.stop_playback();
        self.go_to_frame(frame, cx);
        self.status = format!("Frame {}", self.scene.animation.frame);
    }

    /// Keys of the selected objects (or every key) after/before the playhead.
    fn neighbour_key(&self, forward: bool) -> Option<f32> {
        let frame = self.scene.animation.frame;
        let selected = self.selected_ids();
        let mut frames: Vec<f32> = if selected.is_empty() {
            self.scene.animation.key_frames(None)
        } else {
            selected
                .iter()
                .flat_map(|id| self.scene.animation.key_frames(Some(*id)))
                .collect()
        };
        if frames.is_empty() {
            frames = self.scene.animation.key_frames(None);
        }
        let epsilon = animation::FRAME_EPSILON.max(0.01);
        if forward {
            frames
                .into_iter()
                .filter(|f| *f > frame + epsilon)
                .min_by(f32::total_cmp)
        } else {
            frames
                .into_iter()
                .filter(|f| *f < frame - epsilon)
                .max_by(f32::total_cmp)
        }
    }

    pub(crate) fn execute_anim(
        &mut self,
        command: AnimCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let frame = self.scene.animation.frame;
        match command {
            AnimCommand::TogglePlay => self.toggle_play(window, cx),
            AnimCommand::Step(step) => self.step_to(frame.round() + step as f32, cx),
            AnimCommand::JumpStart => {
                self.step_to(self.scene.animation.frame_start as f32, cx);
            }
            AnimCommand::JumpEnd => self.step_to(self.scene.animation.frame_end as f32, cx),
            AnimCommand::NextKey | AnimCommand::PreviousKey => {
                match self.neighbour_key(command == AnimCommand::NextKey) {
                    Some(key) => self.step_to(key, cx),
                    None => {
                        self.status = "No more keys in that direction".into();
                        cx.notify();
                    }
                }
            }
            AnimCommand::ToggleTimeline => {
                let shown = !self.timeline_visible();
                self.anim.shown = Some(shown);
                self.status = if shown {
                    "Timeline shown · ⌥T hides it".into()
                } else {
                    "Timeline hidden · ⌥T shows it".into()
                };
                cx.notify();
            }
            AnimCommand::ToggleAutokey => {
                self.anim.autokey = !self.anim.autokey;
                if self.anim.autokey {
                    // Recording is pointless where it cannot be seen.
                    self.anim.shown = Some(true);
                    self.status = "Recording: edits add keys at the playhead".into();
                } else {
                    self.status = "Recording off".into();
                }
                cx.notify();
            }
            AnimCommand::InsertKey => self.key_selection(cx),
            AnimCommand::DeleteKey => self.delete_selection_keys(Some(frame), None, cx),
            AnimCommand::ClearKeys => self.delete_selection_keys(None, None, cx),
            AnimCommand::Ease(preset) => {
                let (interpolation, easing) = preset.interpolation();
                self.retime_keys(
                    KeyOptions {
                        interpolation: Some(interpolation),
                        easing: Some(easing),
                        handles: None,
                    },
                    preset.label(),
                    cx,
                );
            }
            AnimCommand::Handles(handles) => self.retime_keys(
                KeyOptions {
                    handles: Some(handles),
                    ..KeyOptions::default()
                },
                handles.label(),
                cx,
            ),
        }
    }

    /// Key `paths` (canonical channels) of `id` at the playhead with their
    /// current values. Rotations keep the turns they were given: a typed 270
    /// is not a quarter turn back, and a drag has already followed its turn.
    fn key_channels(&mut self, id: u64, paths: &[String]) -> usize {
        let frame = self.scene.animation.frame;
        let mut keyed = 0;
        for path in paths {
            let Ok(value) = animation::channel_value(&self.scene, id, path) else {
                continue;
            };
            if animation::insert_key(
                &mut self.scene,
                id,
                path,
                frame,
                value,
                KeyOptions::default(),
            )
            .is_ok()
            {
                keyed += 1;
            }
        }
        keyed
    }

    /// The animation channels behind a field of the selected object. Material
    /// channels name the object's first slot, so with another slot open they
    /// would key a value the field does not show.
    fn key_group(&self, field: Field) -> Option<&'static str> {
        field_group(field)
            .filter(|group| !group.starts_with("material.") || self.active_slot() == 0)
    }

    fn channels_of(&self, id: u64, key: &str) -> Vec<String> {
        animation::resolve_channels(&self.scene, id, key).unwrap_or_default()
    }

    /// `I` over an inspector field: key it (the whole vector for axis fields).
    pub(crate) fn key_field(&mut self, field: Field, cx: &mut Context<Self>) -> bool {
        let (Some(group), Some(id)) = (self.key_group(field), self.selected) else {
            return false;
        };
        let paths = self.channels_of(id, group);
        if paths.is_empty() {
            return false;
        }
        self.end_live_tool(cx);
        let before = self.scene.clone();
        let keyed = self.key_channels(id, &paths);
        if keyed == 0 {
            return false;
        }
        self.history.checkpoint(&before);
        self.mark_edited();
        self.status = format!(
            "Keyed {} at frame {}",
            channel_label(group),
            self.scene.animation.frame
        );
        self.anim.kept = true;
        self.reevaluate(&before.animation, cx);
        true
    }

    /// Remove the key on the playhead's frame from a field's channels (the
    /// whole vector for axis fields): the inspector's key toggle.
    pub(crate) fn unkey_field(&mut self, field: Field, cx: &mut Context<Self>) -> bool {
        let (Some(group), Some(id)) = (self.key_group(field), self.selected) else {
            return false;
        };
        self.end_live_tool(cx);
        let before = self.scene.clone();
        let frame = self.scene.animation.frame;
        let removed = animation::delete_keys(&mut self.scene, id, &[group.to_owned()], Some(frame));
        if removed == 0 {
            return false;
        }
        self.history.checkpoint(&before);
        self.mark_edited();
        self.anim.dock.forget_missing_keys(&self.scene);
        self.status = format!("Deleted the {} key on frame {frame}", channel_label(group));
        self.reevaluate(&before.animation, cx);
        true
    }

    /// `I` in the viewport: key location, rotation and scale of the selection.
    fn key_selection(&mut self, cx: &mut Context<Self>) {
        let ids = self.selected_ids();
        if ids.is_empty() {
            self.status = "Select an object to key".into();
            cx.notify();
            return;
        }
        let before = self.scene.clone();
        let mut keyed = 0;
        for id in &ids {
            let paths = self.channels_of(*id, "transform");
            keyed += self.key_channels(*id, &paths);
        }
        if keyed == 0 {
            self.status = "Nothing to key".into();
            cx.notify();
            return;
        }
        self.history.checkpoint(&before);
        self.mark_edited();
        self.status = format!(
            "Keyed location, rotation and scale of {} object{} at frame {}",
            ids.len(),
            if ids.len() == 1 { "" } else { "s" },
            self.scene.animation.frame
        );
        self.reevaluate(&before.animation, cx);
    }

    /// Delete the selection's keys at `frame` (all keys with `None`), or only
    /// those of `field`.
    pub(crate) fn delete_selection_keys(
        &mut self,
        frame: Option<f32>,
        field: Option<Field>,
        cx: &mut Context<Self>,
    ) {
        let keys = match field.map(|field| self.key_group(field)) {
            Some(Some(group)) => vec![group.to_owned()],
            // No channels would mean every channel below.
            Some(None) => {
                self.status = "That value cannot be keyed".into();
                cx.notify();
                return;
            }
            None => Vec::new(),
        };
        let ids = self.selected_ids();
        let before = self.scene.clone();
        let removed: usize = ids
            .iter()
            .map(|id| animation::delete_keys(&mut self.scene, *id, &keys, frame))
            .sum();
        if removed == 0 {
            self.status = match frame {
                Some(frame) => format!("No keys at frame {frame}"),
                None => "The selection has no keys".into(),
            };
            cx.notify();
            return;
        }
        self.history.checkpoint(&before);
        self.mark_edited();
        self.anim.dock.forget_missing_keys(&self.scene);
        self.status = format!(
            "Deleted {removed} key{}",
            if removed == 1 { "" } else { "s" }
        );
        self.reevaluate(&before.animation, cx);
    }

    /// Apply interpolation or handle types to the timeline's selected keys,
    /// or to every key of the selected objects when none is selected.
    fn retime_keys(&mut self, options: KeyOptions, what: &str, cx: &mut Context<Self>) {
        let before = self.scene.clone();
        let changed = if self.anim.dock.selection.is_empty() {
            self.selected_ids()
                .iter()
                .map(|id| animation::set_interpolation(&mut self.scene, *id, &[], &[], options))
                .sum()
        } else {
            self.anim.dock.retime_selected(&mut self.scene, options)
        };
        if changed == 0 {
            self.status = "Select keys in the timeline first".into();
            cx.notify();
            return;
        }
        self.history.checkpoint(&before);
        self.mark_edited();
        self.status = format!(
            "{what} on {changed} key{}",
            if changed == 1 { "" } else { "s" }
        );
        self.reevaluate(&before.animation, cx);
    }

    /// After an inspector edit: while recording, key the edited field's
    /// channels; otherwise warn when an animated value was changed unkeyed.
    pub(crate) fn after_field_commit(&mut self, field: Field) {
        if !self.anim.autokey {
            if self.field_key_state(field) == Some(KeyState::Changed) {
                self.status = "Change not keyed · I to key, or it resets on frame change".into();
            }
            return;
        }
        let (Some(group), Some(id)) = (self.key_group(field), self.selected) else {
            if field_group(field).is_some() {
                self.status = NOT_THE_FIRST_SLOT.into();
            }
            return;
        };
        let paths = self.channels_of(id, group);
        if self.key_channels(id, &paths) > 0 {
            self.status = format!(
                "Keyed {} at frame {}",
                channel_label(group),
                self.scene.animation.frame
            );
        }
    }

    /// `edit_scene` for a preset or a switch, which changes values of the
    /// selection's material or light that keys may hold. While recording, key
    /// what it changed; otherwise say when that will not last.
    pub(crate) fn edit_look(
        &mut self,
        edit: impl FnOnce(&mut Scene) -> Result<String, String>,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.selected else {
            return;
        };
        let values = |s: &Self| -> Vec<(String, f32)> {
            ["material", "light"]
                .into_iter()
                .flat_map(|section| animation::section_values(&s.scene, id, section))
                // The number a colour was picked by, not one that renders.
                .filter(|(path, _)| path != "light.temperature")
                .collect()
        };
        let before = values(self);
        let material = self.active_material().cloned();
        self.edit_scene(edit, cx);
        let changed: Vec<String> = values(self)
            .into_iter()
            .filter(|value| !before.contains(value))
            .map(|(path, _)| path)
            .collect();
        let note = if self.anim.autokey && !changed.is_empty() {
            // Whole vectors and colours, as a field keys them.
            let mut groups: Vec<&str> = changed
                .iter()
                .map(|path| component_stem(path).map_or(path.as_str(), |(stem, _)| stem))
                .collect();
            groups.dedup();
            let paths: Vec<String> = groups
                .into_iter()
                .flat_map(|group| self.channels_of(id, group))
                .collect();
            let keyed = self.key_channels(id, &paths);
            format!(
                "Recorded {} at frame {}",
                plural(keyed, "key", "keys"),
                self.scene.animation.frame
            )
        } else if self.anim.autokey && self.active_slot() > 0 {
            if self.active_material() == material.as_ref() {
                return;
            }
            NOT_THE_FIRST_SLOT.into()
        } else if changed
            .iter()
            .any(|path| self.channel_key_state(id, path) == Some(KeyState::Changed))
        {
            // Playback would reset it at once.
            self.stop_playback();
            "Change not keyed · I over a value to key it, or it resets on frame change".into()
        } else {
            return;
        };
        self.status = format!("{} · {note}", self.status);
    }

    /// A click on a field's key toggle: key the field at the playhead, or
    /// remove the key it has there. A value still being typed in the row is
    /// what the click means to key, so it goes in first and is never unkeyed.
    pub(crate) fn toggle_field_key(&mut self, field: Field, cx: &mut Context<Self>) {
        let typed = self
            .active_field
            .as_ref()
            .filter(|(active, text)| *text != self.field_edit_text(*active))
            .is_some_and(|(active, _)| self.key_group(*active) == self.key_group(field));
        if self.active_field.is_some() {
            self.commit_field(cx);
            if self.active_field.is_some() {
                return;
            }
        }
        // While recording, the commit has keyed the value already.
        let keyed = self.field_key_state(field) == Some(KeyState::Keyed);
        if !keyed {
            self.key_field(field, cx);
        } else if !typed {
            self.unkey_field(field, cx);
        }
    }

    /// After a move, rotate or scale: while recording, key each transform
    /// group that changed on each dragged object; otherwise warn when an
    /// animated object moved unkeyed.
    pub(crate) fn after_transform(&mut self, drag: &TransformDrag) {
        let changed: Vec<(u64, &'static str)> = drag
            .objects
            .iter()
            .filter_map(|then| Some((self.scene.object(then.id)?, then)))
            .flat_map(|(now, then)| {
                changed_groups(drag.tool, now.transform, then.transform)
                    .into_iter()
                    .map(|group| (now.id, group))
            })
            .collect();
        if !self.anim.autokey {
            let animation = &self.scene.animation;
            if changed.iter().any(|(id, group)| {
                animation.action(*id).is_some_and(|action| {
                    action
                        .curves
                        .iter()
                        .any(|curve| curve.path.starts_with(group))
                })
            }) {
                self.status = "Change not keyed · I to key, or it resets on frame change".into();
            }
            return;
        }
        let mut keyed = 0;
        for (id, group) in changed {
            let paths = self.channels_of(id, group);
            keyed += self.key_channels(id, &paths);
        }
        if keyed > 0 {
            self.status = format!(
                "Recorded {keyed} key{} at frame {}",
                if keyed == 1 { "" } else { "s" },
                self.scene.animation.frame
            );
        }
    }

    /// Whether a field of the selected object can take a key and should say
    /// so: the object is animated and the field has a channel.
    pub(crate) fn field_keyable(&self, field: Field) -> bool {
        self.selected
            .is_some_and(|id| self.scene.animation.action(id).is_some())
            && !matches!(field, Field::Dimensions(_))
            && self.key_group(field).is_some()
    }

    /// The keyed state of a field of the selected object, if it is animated.
    pub(crate) fn field_key_state(&self, field: Field) -> Option<KeyState> {
        let id = self.selected?;
        self.key_group(field)?;
        field_channels(field)
            .iter()
            .filter_map(|path| self.channel_key_state(id, path))
            .max()
    }

    fn channel_key_state(&self, id: u64, path: &str) -> Option<KeyState> {
        let curve = self.scene.animation.curve(id, path)?;
        if curve.keys.is_empty() {
            return None;
        }
        let frame = self.scene.animation.frame;
        let value = animation::channel_value(&self.scene, id, path).ok()?;
        Some(if differs(value, curve.evaluate(frame)) {
            KeyState::Changed
        } else if curve.key_at(frame).is_some() {
            KeyState::Keyed
        } else {
            KeyState::Animated
        })
    }

    /// Animation keys, after modal tools and dialogs had their turn.
    /// Returns whether the key was used.
    pub(crate) fn anim_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        // The part timeline's open context menu takes every key.
        if self.panels.timeline.menu.is_some() {
            return false;
        }
        let visible = self.timeline_visible();
        let pointer = window.mouse_position();
        let over_strip = visible && self.anim.dock.strip.get().contains(&pointer);
        if mods.platform || mods.control || self.is_drawing() {
            if over_strip && crate::command_modifier(mods) {
                return self.dock_clipboard_key(key, cx);
            }
            return false;
        }
        // Over the viewport, I keys the selection's transform.
        let field = self
            .anim
            .field_at(pointer)
            .filter(|_| !self.bounds.get().contains(&pointer));
        // While a feature of the part timeline is selected, its arrows win.
        let feature_keys = self.selected_feature().is_some();
        let command = match key {
            "t" if mods.alt => Some(AnimCommand::ToggleTimeline),
            "i" if mods.alt && self.edit_mode == EditMode::Object => {
                if let Some(field) = field {
                    if !event.is_held {
                        let frame = self.scene.animation.frame;
                        self.delete_selection_keys(Some(frame), Some(field), cx);
                    }
                    return true;
                }
                Some(AnimCommand::DeleteKey)
            }
            "i" if !mods.shift && self.edit_mode == EditMode::Object => {
                if let Some(field) = field {
                    if !self.key_field(field, cx) {
                        self.status = "That value cannot be keyed".into();
                        cx.notify();
                    }
                    return true;
                }
                Some(AnimCommand::InsertKey)
            }
            // ⇧Space plays from anywhere. Space stays the command palette,
            // except over the timeline or while playing.
            "space" if mods.shift && !mods.alt => Some(AnimCommand::TogglePlay),
            "space" if !mods.alt && (self.is_playing() || over_strip) => {
                Some(AnimCommand::TogglePlay)
            }
            "escape" if self.is_playing() => Some(AnimCommand::TogglePlay),
            "left" | "right" if visible && !mods.alt && !feature_keys => {
                let forward = key == "right";
                Some(match (mods.shift, forward) {
                    (true, false) => AnimCommand::JumpStart,
                    (true, true) => AnimCommand::JumpEnd,
                    (false, false) => AnimCommand::Step(-1),
                    (false, true) => AnimCommand::Step(1),
                })
            }
            "up" if visible && !mods.alt && !mods.shift => Some(AnimCommand::NextKey),
            "down" if visible && !mods.alt && !mods.shift => Some(AnimCommand::PreviousKey),
            _ if over_strip => return self.dock_key(key, mods, cx),
            _ => None,
        };
        let Some(command) = command else {
            return false;
        };
        if !event.is_held || matches!(command, AnimCommand::Step(_)) {
            self.execute(Command::Anim(command), window, cx);
        }
        true
    }
}

#[cfg(not(target_family = "wasm"))]
thread_local! {
    /// The scene a capture replaced, restored when it leaves.
    static CAPTURE_SCENE: std::cell::RefCell<Option<Scene>> = const {
        std::cell::RefCell::new(None)
    };
}

#[cfg(not(target_family = "wasm"))]
/// The startup scene's rounded cube hopping across frames 1 to 48 (location
/// and rotation keys, smooth), selected, with its rows open and its keys at
/// frame 24 selected.
fn capture_keyed_cube(s: &mut Studio) -> Option<u64> {
    CAPTURE_SCENE.with(|saved| *saved.borrow_mut() = Some(s.scene.clone()));
    crate::capture::select_named(s, "Rounded cube");
    let id = s.selected?;
    let scene = &mut s.scene;
    scene.animation.frame_start = 1;
    scene.animation.frame_end = 48;
    scene.animation.fps = 24.0;
    let keys = [
        (1.0, [-2.45, 0.59, 0.75], [0.0, 12.0, 0.0]),
        (24.0, [-2.05, 1.85, 1.35], [0.0, 102.0, 30.0]),
        (48.0, [-1.6, 0.59, 1.9], [0.0, 192.0, 0.0]),
    ];
    for (frame, at, degrees) in keys {
        for ((axis, location), angle) in ["x", "y", "z"].into_iter().zip(at).zip(degrees) {
            for (path, value) in [
                (format!("transform.translation.{axis}"), location),
                (format!("transform.rotation.{axis}"), f32::to_radians(angle)),
            ] {
                let _ =
                    animation::insert_key(scene, id, &path, frame, value, KeyOptions::default());
            }
        }
    }
    s.anim.dock.reveal(&s.scene, id);
    s.anim
        .dock
        .groups
        .insert((id, "transform.rotation".to_owned()));
    s.anim.dock.select_frame(&s.scene, id, 24.0);
    s.anim.shown = Some(true);
    Some(id)
}

#[cfg(not(target_family = "wasm"))]
fn leave_capture(s: &mut Studio, _: &mut Window, cx: &mut Context<Studio>) {
    if let Some(scene) = CAPTURE_SCENE.with(|saved| saved.borrow_mut().take()) {
        s.scene = scene;
    }
    s.anim = AnimState::default();
    s.dirty = false;
    crate::capture::select_hero(s, cx);
    s.invalidate(true, cx);
}

#[cfg(not(target_family = "wasm"))]
/// UI capture states (`supersolid --ui-capture DIR shot-u5-timeline`).
pub(crate) fn capture_scenarios() -> Vec<crate::capture::Scenario> {
    vec![
        crate::capture::Scenario {
            // Recording at frame 30, where rotation has a key and location
            // only moves, so the inspector shows both states.
            name: "shot-u5-timeline",
            enter: |s, _, cx| {
                if let Some(id) = capture_keyed_cube(s) {
                    for axis in ["x", "y", "z"] {
                        let path = format!("transform.rotation.{axis}");
                        let Some(value) = s
                            .scene
                            .animation
                            .curve(id, &path)
                            .map(|curve| curve.evaluate(30.0))
                        else {
                            continue;
                        };
                        let _ = animation::insert_key(
                            &mut s.scene,
                            id,
                            &path,
                            30.0,
                            value,
                            KeyOptions::default(),
                        );
                    }
                }
                s.anim.autokey = true;
                s.go_to_frame(30.0, cx);
            },
            leave: leave_capture,
        },
        crate::capture::Scenario {
            // The curve view on Location Y, its key at frame 24 selected
            // with the outgoing handle pulled up (the pair turns aligned).
            name: "shot-u5-curves",
            enter: |s, _, cx| {
                if let Some(id) = capture_keyed_cube(s) {
                    let path = "transform.translation.y";
                    if let Some(curve) = s
                        .scene
                        .animation
                        .action_mut(id)
                        .and_then(|action| action.curve_mut(path))
                    {
                        crate::ui::timeline_dock::drag_handle(curve, 1, true, 31.0, 2.15);
                    }
                    s.anim.dock.show_curve(id, path, 24.0);
                }
                s.go_to_frame(30.0, cx);
            },
            leave: leave_capture,
        },
        crate::capture::Scenario {
            // The interpolation popover over linear keys at frame 1.
            name: "timeline-ease-menu",
            enter: |s, _, cx| {
                if let Some(id) = capture_keyed_cube(s) {
                    let options = KeyOptions {
                        interpolation: Some(animation::Interpolation::Linear),
                        ..KeyOptions::default()
                    };
                    animation::set_interpolation(&mut s.scene, id, &[], &[1.0], options);
                }
                s.anim.dock.menu = true;
                s.go_to_frame(30.0, cx);
            },
            leave: leave_capture,
        },
        crate::capture::Scenario {
            // Shown with nothing animated.
            name: "timeline-empty",
            enter: |s, _, cx| {
                s.anim.shown = Some(true);
                cx.notify();
            },
            leave: leave_capture,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Command;
    use crate::props::{Prop, PropCommand};
    use crate::testing::TestStudio;
    use crate::ui::color_picker::{ColorProp, ColorTarget, MaterialColor};
    use crate::ui::light_inspector::{LightCommand, LightProp};
    use crate::ui::material_slots::SlotCommand;
    use crate::ui::material_tab::{Lobe, MaterialCommand, MaterialProp};
    use supersolid_core::{Light, MaterialPreset, Primitive};

    #[test]
    fn fields_map_to_channels() {
        assert_eq!(
            field_channel(Field::Translation(1)).as_deref(),
            Some("transform.translation.y")
        );
        assert_eq!(
            field_channel(Field::Color(2)).as_deref(),
            Some("material.base_color.b")
        );
        assert_eq!(
            field_channel(Field::Roughness).as_deref(),
            Some("material.specular_roughness")
        );
        assert_eq!(field_channel(Field::Exposure), None);
        assert_eq!(channel_label("transform.translation.x"), "Location X");
        assert_eq!(channel_label("material.base_color.g"), "Base color G");
        assert_eq!(channel_label("light.energy"), "Energy");
        assert_eq!(channel_label("visible"), "Visible");
    }

    #[test]
    fn the_typed_range_stays_in_order_and_in_bounds() {
        let mut animation = Animation::default();
        assert_eq!(RangeProp::End.set(&mut animation, 240.), Ok(()));
        assert_eq!(RangeProp::Start.set(&mut animation, 23.6), Ok(()));
        assert!(RangeProp::Start.set(&mut animation, 241.).is_err());
        assert!(RangeProp::End.set(&mut animation, 23.).is_err());
        assert_eq!((animation.frame_start, animation.frame_end), (24, 240));
        assert_eq!(RangeProp::End.set(&mut animation, 1.0e9), Ok(()));
        assert_eq!(RangeProp::Start.set(&mut animation, -1.0e9), Ok(()));
        assert!(animation.validate().is_ok());
    }

    #[test]
    fn a_whole_turn_is_a_change_to_key() {
        assert!(differs(360f32.to_radians(), 0.));
        assert!(differs(1.0, 1.1));
        assert!(!differs(1.0, 1.00001));
    }

    #[test]
    fn a_drag_changes_what_its_tool_edits_and_ignores_rounding() {
        let then = Transform {
            translation: glam::Vec3::new(3., 0., -2.),
            rotation: glam::Vec3::new(0., 2., 0.),
            scale: glam::Vec3::new(1.1, 0.7, 1.3),
        };
        let rounding = Transform {
            translation: then.translation + 2.0e-6,
            rotation: then.rotation + 2.0e-6,
            scale: then.scale + 2.0e-6,
        };
        for (tool, group) in [
            (Tool::Move, "transform.translation"),
            (Tool::Rotate, "transform.rotation"),
            (Tool::Scale, "transform.scale"),
        ] {
            assert_eq!(changed_groups(tool, rounding, then), [group]);
            assert!(changed_groups(tool, then, then).is_empty());
        }
        // Turning about another pivot moves the object too.
        let orbited = Transform {
            translation: then.translation + 0.5,
            rotation: then.rotation + 0.5,
            ..then
        };
        assert_eq!(
            changed_groups(Tool::Rotate, orbited, then),
            ["transform.translation", "transform.rotation"]
        );
    }

    /// Frames shown over ten seconds of display refreshes, each callback up
    /// to 2 ms early or late.
    fn shown(fps: f32, refresh_hz: f64) -> Vec<f32> {
        let animation = Animation {
            fps,
            frame_start: 1,
            frame_end: 100_000,
            ..Default::default()
        };
        let refresh = Duration::from_secs_f64(1. / refresh_hz);
        (0..(refresh_hz * 10.) as u32)
            .map(|tick| {
                let jitter = f64::from(tick * 7 % 5) * 0.001;
                let elapsed = Duration::from_secs_f64(f64::from(tick) / refresh_hz + jitter);
                let late = Duration::from_millis(2);
                playback_frame(&animation, 1., elapsed.saturating_sub(late), Some(refresh))
            })
            .collect()
    }

    #[test]
    fn playback_shows_every_frame_once_at_the_displays_own_rate() {
        for (tick, frame) in shown(60., 60.).into_iter().enumerate() {
            assert_eq!(frame, tick as f32 + 1.);
        }
        // Half the rate holds each frame for two refreshes, none skipped.
        for (tick, frame) in shown(30., 60.).into_iter().enumerate() {
            assert_eq!(frame, (tick / 2) as f32 + 1.);
        }
    }

    #[test]
    fn playback_loops_over_the_range() {
        let animation = Animation {
            fps: 24.,
            frame_start: 10,
            frame_end: 19,
            ..Default::default()
        };
        let at = |seconds| {
            playback_frame(
                &animation,
                15.,
                Duration::from_secs_f64(seconds),
                Some(Duration::from_secs_f64(1. / 120.)),
            )
        };
        assert_eq!(at(0.), 15.);
        assert_eq!(at(4.1 / 24.), 19.);
        assert_eq!(at(5.1 / 24.), 10.);
        assert_eq!(at(25.1 / 24.), 10.);
    }

    const ROUGHNESS: &str = "material.specular_roughness";

    fn keys(s: &Studio, id: u64, path: &str) -> Vec<(f32, f32)> {
        s.scene
            .animation
            .curve(id, path)
            .map(|curve| {
                curve
                    .keys
                    .iter()
                    .map(|key| (key.frame, key.value))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn animated(mut scene: Scene, id: u64, path: &str) -> TestStudio {
        for (frame, value) in [(1., 0.2), (21., 0.4)] {
            animation::insert_key(&mut scene, id, path, frame, value, KeyOptions::default())
                .unwrap();
        }
        let mut test = TestStudio::open(scene);
        test.update(|s, _, cx| {
            s.select_objects([id].into(), Some(id));
            s.go_to_frame(11., cx);
        });
        test
    }

    #[test]
    fn material_page_edits_are_recorded_or_warned_about() {
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Cube);
        let mut test = animated(scene, id, ROUGHNESS);
        let field = Field::Prop(Prop::Material(MaterialProp::Roughness));
        test.update(|s, _, cx| {
            assert_eq!(s.field_key_state(field), Some(KeyState::Animated));
            // Recording off: the edit would be lost, and says so.
            s.commit_prop(Prop::Material(MaterialProp::Roughness), "0.9", cx);
            assert!(s.status.starts_with("Change not keyed"), "{}", s.status);
            assert_eq!(s.field_key_state(field), Some(KeyState::Changed));
            assert!(s.key_field(field, cx));
            assert_eq!(s.field_key_state(field), Some(KeyState::Keyed));
            assert_eq!(keys(s, id, ROUGHNESS)[1], (11., 0.9));

            s.anim.autokey = true;
            s.go_to_frame(16., cx);
            s.commit_prop(Prop::Material(MaterialProp::Roughness), "0.7", cx);
            assert_eq!(s.status, "Keyed Specular roughness at frame 16");
            assert_eq!(keys(s, id, ROUGHNESS)[2], (16., 0.7));
            s.go_to_frame(1., cx);
            s.go_to_frame(16., cx);
            assert_eq!(s.scene.object_material(id).unwrap().specular_roughness, 0.7);
            assert!(s.history.undo(&mut s.scene));
            assert_eq!(
                keys(s, id, ROUGHNESS).len(),
                3,
                "the key undoes with its edit"
            );
        });
    }

    #[test]
    fn colours_and_lights_are_recorded_too() {
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Cube);
        let lamp = scene.add_light("Lamp", Light::default()).unwrap();
        let mut test = animated(scene, id, ROUGHNESS);
        let color = ColorProp::Hex(ColorTarget::Material(MaterialColor::Base));
        test.update(|s, _, cx| {
            s.anim.autokey = true;
            s.commit_prop(Prop::Color(color), "#FF8000", cx);
            assert_eq!(s.status, "Keyed Base color at frame 11");
            for (channel, value) in [("r", 1.), ("b", 0.)] {
                let path = format!("material.base_color.{channel}");
                assert_eq!(keys(s, id, &path), [(11., value)]);
            }
            let field = Field::Prop(Prop::Color(color));
            assert_eq!(s.field_key_state(field), Some(KeyState::Keyed));
            // One channel off its curve is a changed colour.
            s.anim.autokey = false;
            s.commit_prop(Prop::Color(color), "#FF8040", cx);
            assert_eq!(s.field_key_state(field), Some(KeyState::Changed));

            s.anim.autokey = true;
            s.select_objects([lamp].into(), Some(lamp));
            s.commit_prop(Prop::Light(LightProp::Power), "250 W", cx);
            assert_eq!(keys(s, lamp, "light.energy"), [(11., 250.)]);
        });
    }

    /// A preset or a switch changes values that keys hold, as typing does.
    #[test]
    fn presets_and_switches_are_recorded_or_warned_about() {
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Cube);
        let mut test = animated(scene, id, ROUGHNESS);
        let copper = MaterialCommand::ApplyPreset(MaterialPreset::Copper);
        let coat = MaterialCommand::ToggleLobe(Lobe::Coat);
        let run = |s: &mut Studio, command, w: &mut Window, cx: &mut Context<Studio>| {
            s.execute(Command::Prop(PropCommand::Material(command)), w, cx);
        };
        let roughness = |s: &Studio| s.scene.object_material(id).unwrap().specular_roughness;
        test.update(|s, w, cx| {
            let play = Command::Anim(AnimCommand::TogglePlay);
            s.execute(play, w, cx);
            run(s, copper, w, cx);
            assert!(
                s.status.starts_with("Applied Copper · Change not keyed"),
                "{}",
                s.status
            );
            assert!(!s.is_playing(), "the next frame resets the preset");
            // Nothing that is animated changed.
            s.execute(play, w, cx);
            run(s, coat, w, cx);
            assert_eq!(s.status, "Coat on");
            assert!(s.is_playing());
            s.stop_playback();

            s.go_to_frame(16., cx);
            s.anim.autokey = true;
            run(s, copper, w, cx);
            let applied = roughness(s);
            assert!(
                s.status.starts_with("Applied Copper · Recorded"),
                "{}",
                s.status
            );
            assert_eq!(keys(s, id, ROUGHNESS)[1], (16., applied));
            run(s, coat, w, cx);
            assert_eq!(s.status, "Coat on · Recorded 1 key at frame 16");
            assert_eq!(keys(s, id, "material.coat_weight"), [(16., 1.)]);
            s.go_to_frame(17., cx);
            s.go_to_frame(16., cx);
            assert_eq!(roughness(s), applied);

            assert!(s.history.undo(&mut s.scene));
            assert!(s.history.undo(&mut s.scene));
            assert_eq!(
                keys(s, id, ROUGHNESS).len(),
                2,
                "the keys undo with the preset"
            );

            s.execute(Command::Prop(PropCommand::Slot(SlotCommand::Add)), w, cx);
            run(s, copper, w, cx);
            assert_eq!(s.status, format!("Applied Copper · {NOT_THE_FIRST_SLOT}"));
            assert_eq!(keys(s, id, ROUGHNESS).len(), 2);
        });
    }

    /// A temperature is a way to pick the light's color. The color is what
    /// keys hold, so it must not go back unannounced, nor leave the field
    /// showing the temperature it no longer has.
    #[test]
    fn a_temperature_keys_the_color_it_picks() {
        let mut scene = Scene::empty();
        let light = Light {
            temperature: Some(3000.),
            color: supersolid_core::lighting::kelvin_to_rgb(3000.),
            ..Light::default()
        };
        let lamp = scene.add_light("Lamp", light).unwrap();
        animation::insert_key(
            &mut scene,
            lamp,
            "light.color.g",
            1.,
            0.5,
            KeyOptions::default(),
        )
        .unwrap();
        let mut test = animated(scene, lamp, "light.color.b");
        let temperature = Prop::Light(LightProp::Temperature);
        let field = Field::Prop(temperature);
        let blue = |s: &Studio| animation::channel_value(&s.scene, lamp, "light.color.b").unwrap();
        test.update(|s, w, cx| {
            assert_eq!(s.field_key_state(field), Some(KeyState::Animated));
            s.commit_prop(temperature, "9000", cx);
            assert!(s.status.starts_with("Change not keyed"), "{}", s.status);
            assert_eq!(blue(s), 1.);
            assert_eq!(temperature.value(s), Some(9000.));
            s.go_to_frame(12., cx);
            s.go_to_frame(11., cx);
            assert!(blue(s) < 0.5);
            assert!(temperature.value(s).unwrap() < 5000.);

            s.anim.autokey = true;
            s.commit_prop(temperature, "9000", cx);
            assert_eq!(s.status, "Keyed Color at frame 11");
            s.go_to_frame(12., cx);
            s.go_to_frame(11., cx);
            assert_eq!(blue(s), 1.);
            assert_eq!(temperature.value(s), Some(9000.));

            // Choosing colors by temperature sets one from the number too.
            let by = |on| Command::Prop(PropCommand::Light(LightCommand::UseTemperature(on)));
            s.execute(by(false), w, cx);
            assert_eq!(s.status, "Color set as RGB");
            s.go_to_frame(16., cx);
            s.execute(by(true), w, cx);
            assert!(s.status.contains(" · Recorded"), "{}", s.status);
            assert!(s.unkey_field(field, cx));
        });
    }

    /// Deleting the key of a value that has none must not take the keys of
    /// everything else on that frame with it.
    #[test]
    fn deleting_a_key_over_a_value_without_one_deletes_nothing() {
        const X: &str = "transform.translation.x";
        const TILING: &str = "material.texture_scale.x";
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Cube);
        for path in [X, TILING, ROUGHNESS] {
            animation::insert_key(&mut scene, id, path, 11., 0.5, KeyOptions::default()).unwrap();
        }
        let mut test = animated(scene, id, ROUGHNESS);
        let delete_over = |test: &mut TestStudio, field: Option<Field>| {
            test.update(|s, _, cx| {
                s.delete_selection_keys(Some(11.), field, cx);
                let at_11 = |path| keys(s, id, path).iter().any(|(frame, _)| *frame == 11.);
                (s.status.clone(), [X, TILING, ROUGHNESS].map(at_11))
            })
        };
        test.update(|s, w, cx| {
            s.execute(Command::Prop(PropCommand::Slot(SlotCommand::Add)), w, cx);
            assert_eq!(s.active_slot(), 1);
        });
        let refused = "That value cannot be keyed".to_owned();
        for field in [
            Field::TextureScale(0),
            Field::Prop(Prop::Material(MaterialProp::Roughness)),
            Field::Exposure,
        ] {
            let after = delete_over(&mut test, Some(field));
            assert_eq!(after, (refused.clone(), [true; 3]), "{field:?}");
        }
        test.update(|s, w, cx| {
            let first = Command::Prop(PropCommand::Slot(SlotCommand::Activate(0)));
            s.execute(first, w, cx);
        });
        let after = delete_over(&mut test, Some(Field::TextureScale(0)));
        assert_eq!(after, ("Deleted 1 key".to_owned(), [true, false, true]));
        // Over no field, the whole selection.
        let after = delete_over(&mut test, None);
        assert_eq!(after, ("Deleted 2 keys".to_owned(), [false; 3]));
    }

    /// Material channels name the first slot, so an edit to the second must
    /// not write its value there.
    #[test]
    fn another_material_slot_is_not_keyed_over_the_first() {
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Cube);
        let mut test = animated(scene, id, ROUGHNESS);
        let field = Field::Prop(Prop::Material(MaterialProp::Roughness));
        test.update(|s, w, cx| {
            s.execute(Command::Prop(PropCommand::Slot(SlotCommand::Add)), w, cx);
            assert_eq!(s.active_slot(), 1);
            s.anim.autokey = true;
            s.commit_prop(Prop::Material(MaterialProp::Roughness), "0.9", cx);
            assert!(s.status.starts_with("Not keyed"), "{}", s.status);
            assert_eq!(keys(s, id, ROUGHNESS).len(), 2);
            assert!(!s.field_keyable(field) && !s.key_field(field, cx));
        });
    }
}
