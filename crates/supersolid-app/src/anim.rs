//! Keyframe animation in the editor: the playhead and playback, keying from
//! the viewport and the inspector, auto keying, and the keyed state of
//! inspector fields. Curves and evaluation live in
//! `supersolid_core::animation`; the timeline strip in `ui::timeline_dock`.
//!
//! Evaluation writes animated values into the scene (see the core module),
//! so the viewport, picking and every inspector read the scene at the
//! playhead with no extra plumbing. Moving the playhead re-evaluates and is
//! not an undo step; keys and the frame range are part of the document.
use crate::app::{Command, EditMode, Field, Studio};
use crate::platform::Instant;
use crate::ui::format::plural;
use crate::ui::timeline_dock::{TimelineDockState, component_stem};
use gpui::{Context, KeyDownEvent, Window};
use std::collections::HashMap;
use std::f32::consts::{PI, TAU};
use std::time::Duration;
use supersolid_core::Scene;
use supersolid_core::animation::{self, EasePreset, HandleType, KeyOptions};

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
    started: Instant,
    from: f32,
}

/// Animation state of the editor window.
#[derive(Default)]
pub(crate) struct AnimState {
    /// The user's choice; `None` shows the timeline whenever the scene has keys.
    shown: Option<bool>,
    /// Auto keying: edits at the playhead add keys.
    pub autokey: bool,
    playback: Option<Playback>,
    playback_id: u64,
    /// The inspector field under the pointer, for `I`.
    hovered_field: Option<Field>,
    /// Object rotations as they were typed, by object and axis. A typed 360
    /// means a full turn, where a dragged one is no turn at all.
    typed_rotations: HashMap<(u64, usize), f32>,
    pub dock: TimelineDockState,
}

impl AnimState {
    /// Drop what names objects of a document about to be replaced.
    pub(crate) fn forget_document(&mut self) {
        self.typed_rotations.clear();
        self.dock.forget_document();
    }

    pub(crate) fn note_typed_rotation(&mut self, object: u64, axis: usize, value: f32) {
        self.typed_rotations.insert((object, axis), value);
    }

    /// Whether `value` is still the rotation that was typed for `path`.
    fn is_typed(&self, object: u64, path: &str, value: f32) -> bool {
        rotation_axis(path)
            .and_then(|axis| self.typed_rotations.get(&(object, axis)))
            .is_some_and(|typed| *typed == value)
    }

    pub(crate) fn hover_field(&mut self, field: Field, hovered: bool) {
        if hovered {
            self.hovered_field = Some(field);
        } else if self.hovered_field == Some(field) {
            self.hovered_field = None;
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

fn rotation_axis(path: &str) -> Option<usize> {
    match path.strip_prefix("transform.rotation.")? {
        "x" => Some(0),
        "y" => Some(1),
        _ => Some(2),
    }
}

/// `value` moved by whole turns to lie within half a turn of `near`, so a
/// key never spins the long way round.
fn unwrap_angle(value: f32, near: f32) -> f32 {
    value + ((near - value) / TAU).round() * TAU
}

/// Whether a value is not what its curve gives. Whole turns count only when
/// the angle was typed: that is how they get there on purpose.
fn differs(path: &str, value: f32, expected: f32, typed: bool) -> bool {
    let delta = if rotation_axis(path).is_some() && !typed {
        (value - expected + PI).rem_euclid(TAU) - PI
    } else {
        value - expected
    };
    delta.abs() > 1.0e-4 * expected.abs().max(1.0)
}

const NOT_THE_FIRST_SLOT: &str = "Not keyed · Only the first material slot can be animated";

impl Studio {
    /// Whether the timeline strip shows: the user's choice, else whenever
    /// the scene has keys.
    pub(crate) fn timeline_visible(&self) -> bool {
        self.anim
            .shown
            .unwrap_or_else(|| self.scene.animation.has_keys())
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

    /// Re-evaluate at the playhead after keys changed.
    pub(crate) fn reevaluate(&mut self, cx: &mut Context<Self>) {
        animation::apply(&mut self.scene);
        self.invalidate(true, cx);
    }

    pub(crate) fn stop_playback(&mut self) {
        self.anim.playback = None;
        self.anim.playback_id += 1;
    }

    fn toggle_play(&mut self, cx: &mut Context<Self>) {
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
            started: Instant::now(),
            from,
        });
        self.go_to_frame(from, cx);
        self.status = "Playing · Space to pause".into();
        let id = self.anim.playback_id;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(5))
                    .await;
                let playing = this
                    .update(cx, |s, cx| s.playback_tick(id, cx))
                    .unwrap_or(false);
                if !playing {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    /// Advance playback to the frame the clock has reached, looping over the
    /// range. Frames the viewport cannot keep up with are skipped.
    fn playback_tick(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        if self.anim.playback_id != id {
            return false;
        }
        let Some(playback) = &self.anim.playback else {
            return false;
        };
        let animation = &self.scene.animation;
        let start = animation.frame_start as f32;
        let length = (animation.frame_end - animation.frame_start + 1).max(1) as f32;
        let elapsed = playback.started.elapsed().as_secs_f32() * animation.fps;
        let frame = start + (playback.from - start + elapsed.floor()).rem_euclid(length);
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
            AnimCommand::TogglePlay => self.toggle_play(cx),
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
            AnimCommand::DeleteKey => {
                let field = self.field_under_pointer(window);
                self.delete_selection_keys(Some(frame), field, cx);
            }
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
    /// current values. Rotations are unwrapped toward their curves.
    fn key_channels(&mut self, id: u64, paths: &[String]) -> usize {
        let frame = self.scene.animation.frame;
        let mut keyed = 0;
        for path in paths {
            let Ok(mut value) = animation::channel_value(&self.scene, id, path) else {
                continue;
            };
            if let Some(axis) = rotation_axis(path)
                && !self.anim.is_typed(id, path, value)
                && let Some(curve) = self.scene.animation.curve(id, path)
                && !curve.keys.is_empty()
            {
                let near = curve.evaluate(frame);
                let unwrapped = unwrap_angle(value, near);
                if unwrapped != value {
                    value = unwrapped;
                    if let Some(object) = self.scene.object_mut(id) {
                        object.transform.rotation[axis] = value;
                    }
                }
            }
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
        self.anim.shown.get_or_insert(true);
        self.reevaluate(cx);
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
        self.reevaluate(cx);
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
        self.reevaluate(cx);
    }

    /// The inspector field the pointer is over. A row that went away under
    /// the pointer never said so, which the viewport check makes up for.
    fn field_under_pointer(&self, window: &Window) -> Option<Field> {
        let in_viewport = self.bounds.get().contains(&window.mouse_position());
        self.anim.hovered_field.filter(|_| !in_viewport)
    }

    /// Delete the selection's keys at `frame` (all keys with `None`), or only
    /// those of `field`.
    fn delete_selection_keys(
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
        self.reevaluate(cx);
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
        self.reevaluate(cx);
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
            "Change not keyed · I over a value to key it, or it resets on frame change".into()
        } else {
            return;
        };
        self.status = format!("{} · {note}", self.status);
    }

    /// After a move, rotate or scale: while recording, key each transform
    /// group that changed on each object; otherwise warn when an animated
    /// object moved unkeyed.
    pub(crate) fn after_transform(&mut self, before: &Scene) {
        let changed: Vec<(u64, &'static str)> = self
            .scene
            .objects
            .iter()
            .filter_map(|object| Some((object, before.object(object.id)?)))
            .flat_map(|(now, then)| {
                let (a, b) = (now.transform, then.transform);
                [
                    (a.translation != b.translation, "transform.translation"),
                    (a.rotation != b.rotation, "transform.rotation"),
                    (a.scale != b.scale, "transform.scale"),
                ]
                .into_iter()
                .filter(|(changed, _)| *changed)
                .map(move |(_, group)| (now.id, group))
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
        let typed = self.anim.is_typed(id, path, value);
        Some(if differs(path, value, curve.evaluate(frame), typed) {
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
        if mods.platform || mods.control || self.is_drawing() {
            if self.anim.dock.hovered && self.timeline_visible() && crate::command_modifier(mods) {
                return self.dock_clipboard_key(key, cx);
            }
            return false;
        }
        let visible = self.timeline_visible();
        // While a feature of the part timeline is selected, its arrows win.
        let feature_keys = self.selected_feature().is_some();
        let command = match key {
            "t" if mods.alt => Some(AnimCommand::ToggleTimeline),
            "i" if mods.alt && self.edit_mode == EditMode::Object => Some(AnimCommand::DeleteKey),
            "i" if !mods.shift && self.edit_mode == EditMode::Object => {
                // Over the viewport, I keys the selection's transform.
                if let Some(field) = self.field_under_pointer(window) {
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
            "space" if !mods.alt && (self.is_playing() || (visible && self.anim.dock.hovered)) => {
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
            _ if visible && self.anim.dock.hovered => return self.dock_key(key, mods, cx),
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
    fn rotations_unwrap_toward_their_curve() {
        let value = unwrap_angle(350f32.to_radians(), 0.0);
        assert!((value.to_degrees() + 10.0).abs() < 1e-3);
        let turned = 350f32.to_radians();
        let back = -10f32.to_radians();
        assert!(!differs("transform.rotation.z", turned, back, false));
        assert!(differs("transform.rotation.z", turned, back, true));
        assert!(differs("transform.translation.x", 1.0, 1.1, false));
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
            run(s, copper, w, cx);
            assert!(
                s.status.starts_with("Applied Copper · Change not keyed"),
                "{}",
                s.status
            );
            // Nothing that is animated changed.
            run(s, coat, w, cx);
            assert_eq!(s.status, "Coat on");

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
            test.update(|s, w, cx| {
                s.anim.hovered_field = field;
                s.execute(Command::Anim(AnimCommand::DeleteKey), w, cx);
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
