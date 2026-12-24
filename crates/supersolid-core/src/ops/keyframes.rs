//! Keyframe ops: `insert_keyframe`, `delete_keyframe`, `set_frame`,
//! `set_frame_range` and `set_interpolation`. Paths use the vocabulary of
//! [`crate::animation`]: `location`, `rotation`, `scale`, `transform`,
//! `visible`, and numbers, vectors or colors under `material`, `light`,
//! `camera` and `empty`.
use super::{Outcome, Typed, Values, resolve, set};
use crate::Scene;
use crate::animation::{
    self, ActionSummary, Animation, EasePreset, Easing, HandleType, Interpolation, KeyOptions,
    MAX_FRAME,
};
use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Map;

/// Key an object at `frame` (the scene's current frame by default).
/// `paths` keys the values the object has now; `values` first sets values
/// the way `set` does, then keys them. With neither, location, rotation and
/// scale are keyed. New keys are smooth (Bezier, automatic clamped handles)
/// unless `ease`, `interpolation`, `easing` or `handles` says otherwise;
/// on/off values such as `visible` always step.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct InsertKeyframeOp {
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<f32>,
    /// `location`, `rotation`, `scale`, `transform`, `visible`,
    /// `transform.rotation.z`, `material.base_color`, `light.energy`,
    /// `camera.focal_length_mm` and so on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// Values to set and key, keyed as for `set`:
    /// `{"transform.translation": [0, 1, 0]}`.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub values: Values,
    /// A named ease for the keys (the segment after each key).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ease: Option<EasePreset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interpolation: Option<Interpolation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub easing: Option<Easing>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handles: Option<HandleType>,
}

/// Delete an object's keys at `frame` (the current frame by default), or
/// with `all`, every key on the channels. `paths` limits the channels
/// (every animated channel by default). Values stay where they are.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct DeleteKeyframeOp {
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<f32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    #[serde(default)]
    pub all: bool,
}

/// Move the playhead. Every animated value is evaluated at the new frame,
/// and renders and edits see the scene as it is there.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SetFrameOp {
    pub frame: f32,
}

/// Set the playback range and frame rate (defaults 1 to 120 at 24 fps).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SetFrameRangeOp {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<f32>,
}

/// Change how existing keys interpolate. `paths` limits the channels and
/// `frames` the keys (all of both by default). Give `ease`, or any of
/// `interpolation`, `easing` and `handles`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SetInterpolationOp {
    pub target: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frames: Vec<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ease: Option<EasePreset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interpolation: Option<Interpolation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub easing: Option<Easing>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handles: Option<HandleType>,
}

/// Playback settings and a summary of every animated object, for `info`.
#[derive(Clone, Debug, Serialize)]
pub struct AnimationInfo {
    pub fps: f32,
    pub frame_start: i32,
    pub frame_end: i32,
    pub frame: f32,
    /// Frames that hold at least one key.
    pub key_frames: Vec<f32>,
    pub objects: Vec<ActionSummary>,
}

/// The animation part of `info`, when the scene has any.
pub(super) fn info(scene: &Scene) -> Option<AnimationInfo> {
    let animation = &scene.animation;
    (!animation.is_default()).then(|| AnimationInfo {
        fps: animation.fps,
        frame_start: animation.frame_start,
        frame_end: animation.frame_end,
        frame: animation.frame,
        key_frames: animation.key_frames(None),
        objects: animation::summaries(scene),
    })
}

fn key_options(
    ease: Option<EasePreset>,
    interpolation: Option<Interpolation>,
    easing: Option<Easing>,
    handles: Option<HandleType>,
) -> Result<KeyOptions> {
    let mut options = KeyOptions {
        interpolation,
        easing,
        handles,
    };
    if let Some(preset) = ease {
        ensure!(
            interpolation.is_none(),
            "Give `ease` or `interpolation`, not both"
        );
        let (interpolation, preset_easing) = preset.interpolation();
        options.interpolation = Some(interpolation);
        options.easing = Some(easing.unwrap_or(preset_easing));
    }
    Ok(options)
}

fn frame_or_current(scene: &Scene, frame: Option<f32>) -> Result<f32> {
    let frame = frame.unwrap_or(scene.animation.frame);
    ensure!(
        frame.is_finite() && frame.abs() <= MAX_FRAME,
        "Frame {frame} is out of range (+/- {MAX_FRAME})"
    );
    Ok(frame)
}

/// Evaluate the curves that changed since `before` at the current frame,
/// turning evaluation warnings into notes.
fn reevaluate(scene: &mut Scene, before: &Animation, notes: &mut Vec<String>) {
    notes.extend(animation::apply_changed(scene, before).warnings);
}

/// Check that each of `paths` names at least one animated channel of `id`.
fn ensure_animated(scene: &Scene, id: u64, paths: &[String]) -> Result<()> {
    let name = scene
        .object(id)
        .map(|object| object.name.as_str())
        .unwrap_or_default();
    let Some(action) = scene.animation.action(id) else {
        bail!("`{name}` has no keys");
    };
    for path in paths {
        if !action
            .curves
            .iter()
            .any(|curve| animation::key_covers(path, &curve.path))
        {
            let animated: Vec<&str> = action
                .curves
                .iter()
                .map(|curve| curve.path.as_str())
                .collect();
            bail!(
                "`{path}` is not animated on `{name}` · animated: {}",
                animated.join(", ")
            );
        }
    }
    Ok(())
}

pub(super) fn insert_keyframe(scene: &mut Scene, op: &InsertKeyframeOp) -> Result<Outcome> {
    let id = resolve(scene, &op.target)?;
    let frame = frame_or_current(scene, op.frame)?;
    let options = key_options(op.ease, op.interpolation, op.easing, op.handles)?;
    let mut notes = Vec::new();
    if !op.values.is_empty() {
        // Text cannot be keyed, so nothing here depends on how it was typed.
        notes.extend(set(scene, &op.target, &op.values, &Typed::new())?.notes);
    }
    let mut keys = op.paths.clone();
    keys.extend(op.values.keys().cloned());
    if keys.is_empty() {
        keys.push("transform".into());
    }
    let channels = animation::key_values(scene, id, &keys, frame, options)?;
    // The keyed channels rather than the changed curves: `values` wrote the
    // scene, and keying the value a key already holds changes no curve.
    let evaluated = animation::apply_where(scene, |object, curve| {
        object == id && channels.contains(&curve.path)
    });
    notes.extend(evaluated.warnings);
    let mut outcome = Outcome::object("insert_keyframe", scene, id);
    outcome.changed = channels;
    outcome.notes = notes;
    Ok(outcome)
}

pub(super) fn delete_keyframe(scene: &mut Scene, op: &DeleteKeyframeOp) -> Result<Outcome> {
    let id = resolve(scene, &op.target)?;
    ensure!(
        !(op.all && op.frame.is_some()),
        "Give `frame` or `all`, not both"
    );
    ensure_animated(scene, id, &op.paths)?;
    let frame = if op.all {
        None
    } else {
        Some(frame_or_current(scene, op.frame)?)
    };
    let before = scene.animation.clone();
    let removed = animation::delete_keys(scene, id, &op.paths, frame);
    if removed == 0 {
        let name = &scene.object(id).map(|o| o.name.clone()).unwrap_or_default();
        let frames = scene.animation.key_frames(Some(id));
        let list: Vec<String> = frames.iter().take(12).map(f32::to_string).collect();
        bail!(
            "`{name}` has no keys at frame {} · its keys are at {}",
            frame.unwrap_or_default(),
            list.join(", ")
        );
    }
    let mut notes = vec![format!(
        "Deleted {removed} key{}",
        if removed == 1 { "" } else { "s" }
    )];
    reevaluate(scene, &before, &mut notes);
    let mut outcome = Outcome::object("delete_keyframe", scene, id);
    outcome.changed = op.paths.clone();
    outcome.notes = notes;
    Ok(outcome)
}

pub(super) fn set_frame(scene: &mut Scene, op: &SetFrameOp) -> Result<Outcome> {
    let frame = frame_or_current(scene, Some(op.frame))?;
    let report = animation::set_frame(scene, frame);
    let mut outcome = Outcome::new("set_frame");
    outcome.changed = vec!["frame".into()];
    outcome.notes = report.warnings;
    Ok(outcome)
}

pub(super) fn set_frame_range(scene: &mut Scene, op: &SetFrameRangeOp) -> Result<Outcome> {
    ensure!(
        op.start.is_some() || op.end.is_some() || op.fps.is_some(),
        "Give `start`, `end` or `fps`"
    );
    let animation = &mut scene.animation;
    let mut changed = Vec::new();
    if let Some(start) = op.start {
        animation.frame_start = start;
        changed.push("start".into());
    }
    if let Some(end) = op.end {
        animation.frame_end = end;
        changed.push("end".into());
    }
    if let Some(fps) = op.fps {
        animation.fps = fps;
        changed.push("fps".into());
    }
    ensure!(
        animation.frame_start <= animation.frame_end,
        "The range starts at {} after it ends at {}",
        animation.frame_start,
        animation.frame_end
    );
    ensure!(
        animation.frame_start.unsigned_abs() as f32 <= MAX_FRAME
            && animation.frame_end.unsigned_abs() as f32 <= MAX_FRAME,
        "Frames are limited to +/- {MAX_FRAME}"
    );
    ensure!(
        animation.fps.is_finite() && (1.0..=1000.0).contains(&animation.fps),
        "`fps` must be between 1 and 1000"
    );
    let mut outcome = Outcome::new("set_frame_range");
    outcome.changed = changed;
    Ok(outcome)
}

pub(super) fn set_interpolation(scene: &mut Scene, op: &SetInterpolationOp) -> Result<Outcome> {
    let id = resolve(scene, &op.target)?;
    ensure!(
        op.ease.is_some()
            || op.interpolation.is_some()
            || op.easing.is_some()
            || op.handles.is_some(),
        "Give `ease`, `interpolation`, `easing` or `handles`"
    );
    let options = key_options(op.ease, op.interpolation, op.easing, op.handles)?;
    ensure_animated(scene, id, &op.paths)?;
    let before = scene.animation.clone();
    let changed = animation::set_interpolation(scene, id, &op.paths, &op.frames, options);
    if changed == 0 {
        let frames: Vec<String> = op.frames.iter().map(f32::to_string).collect();
        bail!("No keys at frame {}", frames.join(", "));
    }
    let mut notes = vec![format!(
        "Changed {changed} key{}",
        if changed == 1 { "" } else { "s" }
    )];
    reevaluate(scene, &before, &mut notes);
    let mut outcome = Outcome::object("set_interpolation", scene, id);
    outcome.changed = op.paths.clone();
    outcome.notes = notes;
    Ok(outcome)
}

/// A note for `set` when it writes values that keys drive: like Blender,
/// the value holds until the frame changes unless it is keyed.
pub(super) fn animated_note(scene: &Scene, target: &str, values: &Values) -> Option<String> {
    let id = resolve(scene, target).ok()?;
    let action = scene.animation.action(id)?;
    let animated: Vec<&str> = values
        .keys()
        .map(String::as_str)
        .filter(|key| {
            action
                .curves
                .iter()
                .any(|curve| animation::key_covers(key, &curve.path))
        })
        .collect();
    (!animated.is_empty()).then(|| {
        format!(
            "{} {} animated: the new value holds until the frame changes · key it with insert_keyframe",
            animated.join(", "),
            if animated.len() == 1 { "is" } else { "are" }
        )
    })
}

#[cfg(test)]
mod tests {
    use crate::ops::{Op, apply, apply_batch, info};
    use crate::{Primitive, Scene};
    use serde_json::{Value, json};

    fn op(value: Value) -> Op {
        serde_json::from_value(value).unwrap()
    }

    fn keyed() -> Scene {
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Cube);
        scene.object_mut(id).unwrap().name = "Cube".into();
        let ops: Vec<Op> = [
            json!({"op": "insert_keyframe", "target": "Cube", "frame": 1,
                   "values": {"transform.translation": [0, 0, 0], "transform.rotation_deg.z": 0}}),
            json!({"op": "insert_keyframe", "target": "Cube", "frame": 24,
                   "values": {"transform.translation": [2, 0, 0], "transform.rotation_deg.z": 90}}),
            json!({"op": "insert_keyframe", "target": "Cube", "frame": 48,
                   "values": {"transform.translation": [2, 2, 0], "transform.rotation_deg.z": 180}}),
        ]
        .into_iter()
        .map(op)
        .collect();
        apply_batch(&mut scene, &ops).unwrap();
        scene
    }

    fn translation(scene: &Scene) -> [f32; 3] {
        scene.objects[0].transform.translation.to_array()
    }

    #[test]
    fn keys_set_values_and_evaluate_at_the_playhead() {
        let mut scene = keyed();
        // Keys were made away from the playhead (frame 1): the scene shows frame 1.
        assert_eq!(translation(&scene), [0.0, 0.0, 0.0]);
        let channels: Vec<&str> = scene.animation.actions[0]
            .curves
            .iter()
            .map(|curve| curve.path.as_str())
            .collect();
        assert_eq!(
            channels,
            [
                "transform.translation.x",
                "transform.translation.y",
                "transform.translation.z",
                "transform.rotation.z"
            ]
        );
        apply(&mut scene, &op(json!({"op": "set_frame", "frame": 24}))).unwrap();
        assert_eq!(translation(&scene), [2.0, 0.0, 0.0]);
        let z = scene.objects[0].transform.rotation.z.to_degrees();
        assert!((z - 90.0).abs() < 1e-3, "{z}");
        apply(&mut scene, &op(json!({"op": "set_frame", "frame": 30}))).unwrap();
        let [x, y, _] = translation(&scene);
        assert!((x - 2.0).abs() < 1e-5 && y > 0.0 && y < 2.0, "{x} {y}");
        let summary = serde_json::to_value(info(&scene)).unwrap();
        assert_eq!(summary["animation"]["frame"], json!(30.0));
        assert_eq!(summary["animation"]["key_frames"], json!([1.0, 24.0, 48.0]));
        assert_eq!(summary["animation"]["objects"][0]["name"], "Cube");
    }

    #[test]
    fn interpolation_ops_change_the_shape() {
        let mut scene = keyed();
        let outcome = apply(
            &mut scene,
            &op(json!({"op": "set_interpolation", "target": "Cube",
                       "paths": ["location"], "frames": [24], "ease": "constant"})),
        )
        .unwrap();
        assert_eq!(outcome.notes[0], "Changed 3 keys");
        apply(&mut scene, &op(json!({"op": "set_frame", "frame": 40}))).unwrap();
        assert_eq!(translation(&scene), [2.0, 0.0, 0.0]);
        // Rotation keeps its Bezier keys.
        let z = scene.objects[0].transform.rotation.z.to_degrees();
        assert!(z > 90.0 && z < 180.0, "{z}");
        let error = apply(
            &mut scene,
            &op(
                json!({"op": "set_interpolation", "target": "Cube", "paths": ["scale"],
                       "interpolation": "linear"}),
            ),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("not animated"), "{error:#}");
        assert!(
            apply(
                &mut scene,
                &op(json!({"op": "set_interpolation", "target": "Cube",
                           "ease": "bounce", "interpolation": "linear"})),
            )
            .is_err()
        );
    }

    #[test]
    fn deleting_keys_by_frame_and_clearing() {
        let mut scene = keyed();
        let outcome = apply(
            &mut scene,
            &op(
                json!({"op": "delete_keyframe", "target": "Cube", "frame": 24,
                       "paths": ["transform.rotation_deg"]}),
            ),
        )
        .unwrap();
        assert_eq!(outcome.notes[0], "Deleted 1 key");
        let error = apply(
            &mut scene,
            &op(json!({"op": "delete_keyframe", "target": "Cube", "frame": 12})),
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("1, 24, 48"), "{error:#}");
        apply(
            &mut scene,
            &op(json!({"op": "delete_keyframe", "target": "Cube", "all": true})),
        )
        .unwrap();
        assert!(scene.animation.actions.is_empty());
        assert!(
            apply(
                &mut scene,
                &op(json!({"op": "delete_keyframe", "target": "Cube", "all": true})),
            )
            .is_err()
        );
    }

    #[test]
    fn key_ops_leave_unkeyed_edits_alone() {
        let mut scene = keyed();
        apply(&mut scene, &op(json!({"op": "set_frame", "frame": 24}))).unwrap();
        for edit in [
            json!({"op": "insert_keyframe", "target": "Cube", "paths": ["location"]}),
            json!({"op": "set_interpolation", "target": "Cube", "paths": ["location"],
                   "ease": "linear"}),
            json!({"op": "delete_keyframe", "target": "Cube", "frame": 48,
                   "paths": ["location"]}),
        ] {
            scene.objects[0].transform.rotation.z = 0.25;
            apply(&mut scene, &op(edit.clone())).unwrap();
            assert_eq!(scene.objects[0].transform.rotation.z, 0.25, "{edit}");
        }
        // Setting and keying the value a key away from the playhead already
        // holds still leaves the scene as it is at the playhead.
        apply(
            &mut scene,
            &op(
                json!({"op": "insert_keyframe", "target": "Cube", "frame": 1,
                       "values": {"transform.translation": [0, 0, 0]}}),
            ),
        )
        .unwrap();
        assert_eq!(translation(&scene), [2.0, 0.0, 0.0]);
    }

    #[test]
    fn frame_range_and_set_notes() {
        let mut scene = keyed();
        apply(
            &mut scene,
            &op(json!({"op": "set_frame_range", "start": 1, "end": 48, "fps": 30})),
        )
        .unwrap();
        assert_eq!(
            (scene.animation.frame_start, scene.animation.frame_end),
            (1, 48)
        );
        assert_eq!(scene.animation.fps, 30.0);
        assert!(
            apply(
                &mut scene,
                &op(json!({"op": "set_frame_range", "start": 60}))
            )
            .is_err()
        );
        assert!(apply(&mut scene, &op(json!({"op": "set_frame_range", "fps": 0}))).is_err());
        assert!(apply(&mut scene, &op(json!({"op": "set_frame_range"}))).is_err());
        let outcome = apply(
            &mut scene,
            &op(json!({"op": "set", "target": "Cube",
                       "values": {"transform.translation.y": 5, "transform.scale": [2, 2, 2]}})),
        )
        .unwrap();
        assert_eq!(outcome.notes.len(), 1, "{:?}", outcome.notes);
        assert!(outcome.notes[0].starts_with("transform.translation.y is animated"));
    }

    #[test]
    fn keying_without_paths_keys_the_transform() {
        let mut scene = Scene::empty();
        scene.add(Primitive::Sphere);
        let target = scene.objects[0].name.clone();
        let outcome = apply(
            &mut scene,
            &op(json!({"op": "insert_keyframe", "target": target, "ease": "ease_in_out"})),
        )
        .unwrap();
        assert_eq!(outcome.changed.len(), 9);
        let key = scene.animation.actions[0].curves[0].keys[0];
        assert_eq!(key.interpolation, crate::Interpolation::Cubic);
        assert_eq!(key.easing, crate::Easing::InOut);
        let error = apply(
            &mut scene,
            &op(json!({"op": "insert_keyframe", "target": target, "paths": ["name"]})),
        )
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("cannot be animated"),
            "{error:#}"
        );
    }
}
