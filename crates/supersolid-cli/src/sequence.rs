//! Animation output for `solid render`. `--frame N` renders the scene as
//! it is at one frame; `--frames A-B` renders a numbered PNG sequence with
//! one renderer (the GPU starts once), evaluating the animation per frame;
//! `--mp4` then encodes the sequence with ffmpeg when it is on the PATH.
use crate::output::Output;
use crate::{RenderArgs, cad, document, render};
use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use serde_json::json;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;
use supersolid_core::animation::{self, MAX_FRAME};

/// Longest sequence one command renders.
const MAX_FRAMES: i64 = 100_000;

#[derive(Args, Clone, Debug, Default)]
pub struct FrameArgs {
    /// Render the animation at this frame (default: the scene's current frame).
    #[arg(long, allow_hyphen_values = true, conflicts_with = "frames")]
    pub frame: Option<f32>,
    /// Render frames A-B (or `scene` for the scene's frame range) as a PNG
    /// sequence. `#`s in --out become the zero-padded frame number, as in
    /// out/frame_####.png; without any, `_####` is added before the extension.
    #[arg(long, value_parser = parse_frames)]
    pub frames: Option<Frames>,
    /// Also encode the sequence as an H.264 MP4 at the scene's frame rate
    /// (needs ffmpeg on the PATH).
    #[arg(long, requires = "frames")]
    pub mp4: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frames {
    /// The scene's playback range.
    Scene,
    Range(i32, i32),
}

fn parse_frames(value: &str) -> Result<Frames, String> {
    let value = value.trim();
    if matches!(value, "scene" | "range" | "all") {
        return Ok(Frames::Scene);
    }
    let number = |text: &str| {
        text.trim()
            .parse::<i32>()
            .map_err(|_| format!("`{value}` is not a frame range such as 1-120"))
    };
    // The separator is the first `-` after the start (which may be negative).
    let split = value
        .char_indices()
        .skip(1)
        .find(|(_, c)| *c == '-' || *c == ':')
        .map(|(index, _)| index);
    let (start, end) = match split {
        Some(index) => (number(&value[..index])?, number(&value[index + 1..])?),
        None => {
            let frame = number(value)?;
            (frame, frame)
        }
    };
    if start > end {
        return Err(format!("The range {start}-{end} ends before it starts"));
    }
    Ok(Frames::Range(start, end))
}

/// An output path with a frame number field.
#[derive(Clone, Debug, PartialEq)]
struct Pattern {
    prefix: String,
    width: usize,
    suffix: String,
}

impl Pattern {
    fn new(output: &Path) -> Result<Self> {
        let text = output
            .to_str()
            .context("The output path must be valid UTF-8")?;
        // Only the file name numbers frames: folders may have a `#` of their
        // own, such as "Client #3".
        let name_start = text.rfind(['/', '\\']).map_or(0, |index| index + 1);
        if let Some(last) = text[name_start..].rfind('#') {
            let end = name_start + last + 1;
            let begin = name_start + text[name_start..end].trim_end_matches('#').len();
            return Ok(Self {
                prefix: text[..begin].to_owned(),
                width: end - begin,
                suffix: text[end..].to_owned(),
            });
        }
        let (stem, extension) = match text[name_start..].rfind('.') {
            Some(dot) if dot > 0 => text.split_at(name_start + dot),
            _ => (text, ".png"),
        };
        Ok(Self {
            prefix: format!("{stem}_"),
            width: 4,
            suffix: extension.to_owned(),
        })
    }

    fn path(&self, frame: i32) -> PathBuf {
        let width = self.width;
        PathBuf::from(format!("{}{frame:0width$}{}", self.prefix, self.suffix))
    }

    /// The pattern in ffmpeg's image sequence syntax.
    fn ffmpeg(&self) -> String {
        format!(
            "{}%0{}d{}",
            self.prefix.replace('%', "%%"),
            self.width,
            self.suffix.replace('%', "%%")
        )
    }

    fn display(&self) -> String {
        format!("{}{}{}", self.prefix, "#".repeat(self.width), self.suffix)
    }
}

/// `solid render`: one image, or a sequence with `--frames`.
pub fn run(args: RenderArgs, out: &mut Output) -> Result<()> {
    let mut scene = document::load(&args.file, out)?;
    let parts = cad::regenerate_pending(&mut scene)?;
    out.parts(&parts);
    let output = match &args.out {
        Some(path) => path.clone(),
        None => render::default_output(&scene, &args.file)?,
    };
    let Some(frames) = args.frames.frames else {
        let evaluation = match args.frames.frame {
            Some(frame) => {
                ensure!(
                    frame.is_finite() && frame.abs() <= MAX_FRAME,
                    "Frame {frame} is out of range"
                );
                animation::set_frame(&mut scene, frame)
            }
            None => animation::apply(&mut scene),
        };
        for warning in &evaluation.warnings {
            out.note(warning);
        }
        let report = render::render(scene, &output, &args.options)?;
        out.render(&report);
        return Ok(());
    };
    let (start, end) = match frames {
        Frames::Scene => (scene.animation.frame_start, scene.animation.frame_end),
        Frames::Range(start, end) => (start, end),
    };
    ensure!(
        i64::from(end) - i64::from(start) < MAX_FRAMES,
        "Render at most {MAX_FRAMES} frames at once"
    );
    let pattern = Pattern::new(&output)?;
    // A sequence gets its own folder: create it, and the video's.
    let folders = [Some(pattern.path(start)), args.frames.mp4.clone()];
    for path in folders.iter().flatten() {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Could not create the folder {}", parent.display()))?;
        }
    }
    render::check(&scene, &pattern.path(start), &args.options)?;
    if !scene.animation.has_keys() {
        out.note("The scene has no keys: every frame is the same");
    }
    let started = Instant::now();
    let mut denoiser = render::denoiser(&args.options)?;
    let mut renderer = render::renderer(&args.options)?;
    let count = (end - start + 1) as usize;
    let progress = std::io::stderr().is_terminal();
    let mut reports = Vec::with_capacity(count);
    for (index, frame) in (start..=end).enumerate() {
        let mut frame_scene = scene.clone();
        let evaluation = animation::set_frame(&mut frame_scene, frame as f32);
        for warning in &evaluation.warnings {
            out.note(warning);
        }
        let path = pattern.path(frame);
        let report = render::render_with(
            &mut renderer,
            denoiser.as_mut(),
            index as u64 + 1,
            frame_scene,
            &path,
            &args.options,
        )
        .with_context(|| format!("Rendering frame {frame} failed"))?;
        if progress {
            eprint!(
                "\rframe {frame} ({}/{count}) {:.2} s   ",
                index + 1,
                report.seconds
            );
        }
        reports.push(report);
    }
    if progress {
        eprintln!();
    }
    let seconds = started.elapsed().as_secs_f64();
    let first = &reports[0];
    out.line(format!(
        "Rendered {count} frame{} ({start}-{end}) to {} ({}x{}, {}, {} samples) in {:.1} s, {:.2} s per frame on {} ({})",
        if count == 1 { "" } else { "s" },
        pattern.display(),
        first.width,
        first.height,
        first.mode,
        first.samples,
        seconds,
        seconds / count as f64,
        first.device,
        first.backend
    ));
    for report in &reports {
        for note in &report.notes {
            out.note(note);
        }
    }
    let fps = scene.animation.fps;
    let mut sequence = json!({
        "start": start,
        "end": end,
        "count": count,
        "pattern": pattern.display(),
        "fps": fps,
        "seconds": (seconds * 1000.0).round() / 1000.0,
        "files": reports.iter().map(|report| report.output.clone()).collect::<Vec<_>>(),
        "render": first,
    });
    if let Some(mp4) = &args.frames.mp4 {
        if encode(&pattern, start, fps, mp4)? {
            out.line(format!("Encoded {} at {fps} fps", mp4.display()));
            sequence["mp4"] = json!(mp4);
        } else {
            out.note(&format!(
                "ffmpeg is not on the PATH, so {} was not written · the PNG frames are ready to encode",
                mp4.display()
            ));
        }
    }
    out.set("sequence", sequence);
    Ok(())
}

/// Encode a PNG sequence with ffmpeg. `Ok(false)` when ffmpeg is missing.
fn encode(pattern: &Pattern, start: i32, fps: f32, output: &Path) -> Result<bool> {
    if Command::new("ffmpeg").arg("-version").output().is_err() {
        return Ok(false);
    }
    let result = Command::new("ffmpeg")
        .args(["-y", "-hide_banner", "-loglevel", "error", "-framerate"])
        .arg(fps.to_string())
        .arg("-start_number")
        .arg(start.to_string())
        .arg("-i")
        .arg(pattern.ffmpeg())
        // H.264 in yuv420p needs even sizes.
        .args([
            "-vf",
            "pad=ceil(iw/2)*2:ceil(ih/2)*2",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-crf",
            "18",
            "-movflags",
            "+faststart",
        ])
        .arg(output)
        .output()
        .context("Could not run ffmpeg")?;
    if !result.status.success() {
        bail!(
            "ffmpeg could not encode {}: {}",
            output.display(),
            String::from_utf8_lossy(&result.stderr).trim()
        );
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_ranges_parse() {
        assert_eq!(parse_frames("1-120"), Ok(Frames::Range(1, 120)));
        assert_eq!(parse_frames("24"), Ok(Frames::Range(24, 24)));
        assert_eq!(parse_frames("-10-10"), Ok(Frames::Range(-10, 10)));
        assert_eq!(parse_frames("1:48"), Ok(Frames::Range(1, 48)));
        assert_eq!(parse_frames("scene"), Ok(Frames::Scene));
        assert!(parse_frames("48-1").is_err());
        assert!(parse_frames("a-b").is_err());
    }

    #[test]
    fn output_patterns_number_frames() {
        let pattern = Pattern::new(Path::new("out/frame_####.png")).unwrap();
        assert_eq!(pattern.path(7), PathBuf::from("out/frame_0007.png"));
        assert_eq!(pattern.ffmpeg(), "out/frame_%04d.png");
        let pattern = Pattern::new(Path::new("shots/a.b/turn.png")).unwrap();
        assert_eq!(pattern.path(12), PathBuf::from("shots/a.b/turn_0012.png"));
        let pattern = Pattern::new(Path::new("render##")).unwrap();
        assert_eq!(pattern.path(120), PathBuf::from("render120"));
        let pattern = Pattern::new(Path::new("shots/a.b/turn")).unwrap();
        assert_eq!(pattern.path(3), PathBuf::from("shots/a.b/turn_0003.png"));
    }

    #[test]
    fn only_the_file_name_numbers_frames() {
        let pattern = Pattern::new(Path::new("Client #3/shot.png")).unwrap();
        assert_eq!(pattern.path(1), PathBuf::from("Client #3/shot_0001.png"));
        assert_eq!(pattern.display(), "Client #3/shot_####.png");
        let pattern = Pattern::new(Path::new("Client #3/shot##.png")).unwrap();
        assert_eq!(pattern.path(12), PathBuf::from("Client #3/shot12.png"));
        assert_eq!(pattern.ffmpeg(), "Client #3/shot%02d.png");
    }
}
