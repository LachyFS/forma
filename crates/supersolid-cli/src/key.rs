//! `solid key`: keyframes from the command line. Each subcommand runs one
//! of the shared keyframe ops (`insert_keyframe`, `delete_keyframe`,
//! `set_interpolation`, `set_frame`, `set_frame_range`), so scripts can use
//! the same ops through `solid exec`.
use crate::output::Output;
use crate::{document, edit, parse_assignments};
use anyhow::{Result, bail};
use clap::{Args, Subcommand};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::path::PathBuf;
use supersolid_core::animation::{EasePreset, Easing, HandleType, Interpolation};
use supersolid_core::ops::{
    self, DeleteKeyframeOp, InsertKeyframeOp, Op, SetFrameOp, SetFrameRangeOp, SetInterpolationOp,
};

#[derive(Args)]
pub struct KeyArgs {
    #[command(subcommand)]
    command: KeyCommand,
}

#[derive(Subcommand)]
enum KeyCommand {
    /// Key an object at a frame. Paths key current values (location,
    /// rotation, scale, transform, visible, material.base_color,
    /// light.energy, camera.focal_length_mm...); key=value pairs set and
    /// key new values. With neither, location, rotation and scale are keyed.
    Insert {
        file: PathBuf,
        target: String,
        /// Paths and/or key=value pairs. Flags may follow them.
        items: Vec<String>,
        /// Frame to key (default: the scene's current frame).
        #[arg(long, allow_hyphen_values = true)]
        frame: Option<f32>,
        #[command(flatten)]
        shape: Shape,
    },
    /// Delete keys at a frame (default: the current frame), or every key
    /// with --all. Paths limit the channels.
    Delete {
        file: PathBuf,
        target: String,
        paths: Vec<String>,
        #[arg(long, allow_hyphen_values = true, conflicts_with = "all")]
        frame: Option<f32>,
        #[arg(long)]
        all: bool,
    },
    /// Change how existing keys interpolate. Paths limit the channels and
    /// --frames the keys.
    Interpolation {
        file: PathBuf,
        target: String,
        paths: Vec<String>,
        /// Comma-separated key frames (default: every key).
        #[arg(long, value_delimiter = ',', allow_hyphen_values = true)]
        frames: Vec<f32>,
        #[command(flatten)]
        shape: Shape,
    },
    /// Move the playhead. Animated values are evaluated there and saved.
    Frame {
        file: PathBuf,
        #[arg(allow_hyphen_values = true)]
        frame: f32,
    },
    /// Set the playback range and frame rate.
    Range {
        file: PathBuf,
        #[arg(long, allow_hyphen_values = true)]
        start: Option<i32>,
        #[arg(long, allow_hyphen_values = true)]
        end: Option<i32>,
        #[arg(long)]
        fps: Option<f32>,
    },
    /// List animated objects, their channels and key frames.
    List {
        file: PathBuf,
        /// Only this object.
        target: Option<String>,
    },
}

#[derive(Args, Default)]
struct Shape {
    /// smooth, linear, constant, ease-in, ease-out, ease-in-out, back,
    /// bounce or elastic.
    #[arg(long, value_parser = parse_enum::<EasePreset>)]
    ease: Option<EasePreset>,
    /// constant, linear, bezier, sine, quad, cubic, quart, quint, expo,
    /// circ, back, bounce or elastic.
    #[arg(long, value_parser = parse_enum::<Interpolation>)]
    interpolation: Option<Interpolation>,
    /// Which end an easing interpolation eases: auto, in, out or in-out.
    #[arg(long, value_parser = parse_enum::<Easing>)]
    easing: Option<Easing>,
    /// Bezier handles: auto-clamped, auto, vector, aligned or free.
    #[arg(long, value_parser = parse_enum::<HandleType>)]
    handles: Option<HandleType>,
}

/// Parse a snake_case serde enum, accepting `-` for `_`.
fn parse_enum<T: DeserializeOwned>(value: &str) -> Result<T, String> {
    let name = value.trim().to_lowercase().replace('-', "_");
    serde_json::from_value(Value::String(name)).map_err(|_| format!("unknown value `{value}`"))
}

pub fn run(args: KeyArgs, out: &mut Output) -> Result<()> {
    match args.command {
        KeyCommand::Insert {
            file,
            target,
            items,
            frame,
            shape,
        } => {
            let (pairs, paths): (Vec<String>, Vec<String>) =
                items.into_iter().partition(|item| item.contains('='));
            edit(
                &file,
                Op::InsertKeyframe(InsertKeyframeOp {
                    target,
                    frame,
                    paths,
                    values: parse_assignments(&pairs)?,
                    ease: shape.ease,
                    interpolation: shape.interpolation,
                    easing: shape.easing,
                    handles: shape.handles,
                }),
                out,
            )
        }
        KeyCommand::Delete {
            file,
            target,
            paths,
            frame,
            all,
        } => edit(
            &file,
            Op::DeleteKeyframe(DeleteKeyframeOp {
                target,
                frame,
                paths,
                all,
            }),
            out,
        ),
        KeyCommand::Interpolation {
            file,
            target,
            paths,
            frames,
            shape,
        } => edit(
            &file,
            Op::SetInterpolation(SetInterpolationOp {
                target,
                paths,
                frames,
                ease: shape.ease,
                interpolation: shape.interpolation,
                easing: shape.easing,
                handles: shape.handles,
            }),
            out,
        ),
        KeyCommand::Frame { file, frame } => edit(&file, Op::SetFrame(SetFrameOp { frame }), out),
        KeyCommand::Range {
            file,
            start,
            end,
            fps,
        } => edit(
            &file,
            Op::SetFrameRange(SetFrameRangeOp { start, end, fps }),
            out,
        ),
        KeyCommand::List { file, target } => list(&file, target.as_deref(), out),
    }
}

fn list(file: &PathBuf, target: Option<&str>, out: &mut Output) -> Result<()> {
    let scene = document::load(file, out)?;
    let only = target
        .map(|target| ops::resolve(&scene, target))
        .transpose()?;
    let animation = &scene.animation;
    out.line(format!(
        "{} · frames {} to {} at {} fps · playhead at {}",
        file.display(),
        animation.frame_start,
        animation.frame_end,
        animation.fps,
        animation.frame
    ));
    let summaries: Vec<_> = supersolid_core::animation::summaries(&scene)
        .into_iter()
        .filter(|summary| only.is_none_or(|id| id == summary.object))
        .collect();
    if summaries.is_empty() {
        match target {
            Some(target) => bail!("`{target}` has no keys"),
            None => out.line("  no keys".to_owned()),
        }
    }
    for summary in &summaries {
        let frames = animation.key_frames(Some(summary.object));
        out.line(format!(
            "  {} · keys at {}",
            summary.name,
            frames
                .iter()
                .map(f32::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ));
        for channel in &summary.channels {
            out.line(format!(
                "    {} · {} key{} from {} to {} · {} now",
                channel.path,
                channel.keys,
                if channel.keys == 1 { "" } else { "s" },
                channel.first,
                channel.last,
                (channel.value * 1.0e4).round() / 1.0e4
            ));
        }
    }
    out.set("file", json!(file));
    out.set(
        "animation",
        json!({
            "fps": animation.fps,
            "frame_start": animation.frame_start,
            "frame_end": animation.frame_end,
            "frame": animation.frame,
            "key_frames": animation.key_frames(only),
            "objects": summaries,
        }),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        command: KeyCommand,
    }

    #[test]
    fn flags_may_follow_items() {
        let cli = Cli::try_parse_from([
            "key",
            "insert",
            "scene.supersolid",
            "Ball",
            "transform.translation=-1.5,0.5,0",
            "location",
            "--ease",
            "ease-in-out",
            "--frame",
            "-4",
        ])
        .unwrap();
        let KeyCommand::Insert {
            items,
            frame,
            shape,
            ..
        } = cli.command
        else {
            panic!("not an insert");
        };
        assert_eq!(items, ["transform.translation=-1.5,0.5,0", "location"]);
        assert_eq!(frame, Some(-4.0));
        assert_eq!(shape.ease, Some(EasePreset::EaseInOut));
    }
}
