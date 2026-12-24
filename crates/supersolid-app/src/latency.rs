//! `--latency-bench FILE [FILTER...]`: how many display refreshes pass between
//! an input and the frame that shows its result.
//!
//! The bench drives the real window: every input goes through GPUI's event
//! dispatch, the app's own handlers, the render worker, and `Window::draw`,
//! exactly as a pointer or key would. It replaces two things only. The display
//! link is a virtual 120 Hz clock, because macOS stops the real one for a
//! hidden window or a sleeping display and the bench must not take the focus;
//! and frames are drawn but not handed to the compositor.
//!
//! An input that lands between refresh `k - 1` and refresh `k` is on time when
//! the draw that starts at `k` shows its result and ends before `k + 1`. Every
//! further refresh adds one to its `frames_late`. "Shows its result" means the
//! next draw for overlay-only work (hover, tool ghosts, the sketch cursor), a
//! 3D frame rendered from the changed scene or camera for everything else, and
//! for CAD drags a solid with the dragged value. A frame counts only when the
//! renderer drew it anew: one that repeats the last picture shows nothing.
use crate::app::{Command, EditMode, Field, Studio, Tool};
use crate::cad_tools::{Tool as CadTool, ToolCommand};
use crate::sketch::{DrawCommand, DrawTool};
use crate::timeline::TimelineCommand;
use anyhow::{Context as _, Result, ensure};
use glam::{Vec2, Vec3};
use gpui::{
    AnyWindowHandle, App, AsyncApp, Context, KeyDownEvent, Keystroke, Modifiers, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput, ScrollDelta, ScrollEvent, Window,
    WindowHandle, point, px,
};
use std::{
    cell::Cell,
    fmt::Write as _,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};
use supersolid_core::{
    FeatureKind, Mesh, ObjectData, Primitive, Scene, Sketch, SketchCurve, SketchPlane,
};
use supersolid_render::RenderMode;

/// One refresh at 120 Hz.
pub(crate) const PERIOD: Duration = Duration::from_nanos(8_333_333);
/// Measured inputs per interaction, one per refresh as a 120 Hz pointer sends.
const INPUTS: usize = 120;
/// Inputs before the measured ones. The first is reported on its own: it pays
/// for anything built lazily.
const WARM_UP: usize = 12;
/// Where in the refresh interval inputs land, as fractions of it.
const PHASES: [f64; 5] = [0.1, 0.5, 0.9, 0.3, 0.7];
/// Refreshes to wait for results after the last input.
const DRAIN: u64 = 240;

/// What makes an input's result visible.
#[derive(Clone, Copy)]
enum Shows {
    /// Drawn by the UI itself in the next draw.
    Overlay,
    /// A 3D frame of the camera and scene the input left.
    Viewport,
    /// A 3D frame whose solid has the dragged value: the value wanted, and
    /// the value of the solid in the scene as last submitted.
    Solid {
        wanted: fn(&Studio) -> u64,
        shown: fn(&Studio) -> u64,
    },
}

/// One interaction, ready to run.
struct Drive {
    shows: Shows,
    press: Vec<PlatformInput>,
    input: Box<dyn FnMut(usize) -> Vec<PlatformInput>>,
    release: Vec<PlatformInput>,
    /// Pointer moves and scrolls merge while the app is busy; clicks and keys
    /// do not.
    coalesces: bool,
}

type Setup = fn(&mut Studio, &mut Window, &mut Context<Studio>) -> Option<Drive>;

struct Interaction {
    name: &'static str,
    setup: Setup,
}

/// Results of one interaction in one scene.
#[derive(Default)]
struct Outcome {
    scene: &'static str,
    interaction: &'static str,
    measured: usize,
    coalesced: usize,
    unchanged: usize,
    unfinished: usize,
    /// 3D frames painted, and how many of them were the last picture again.
    frames: usize,
    repeated: usize,
    first_ms: f64,
    settle_ms: Option<f64>,
    latency: Vec<f64>,
    late: Vec<f64>,
    event: Vec<f64>,
    draw: Vec<f64>,
    /// How long each draw waited for its 3D frame, not counted in `draw`.
    wait: Vec<f64>,
    render: Vec<f64>,
    gpu: Vec<f64>,
    /// Width of the 3D frames, which shrink while a costly view moves.
    width: Vec<f64>,
}

pub fn start(window: WindowHandle<Studio>, output: PathBuf, filter: Vec<String>, cx: &mut App) {
    cx.spawn(
        async move |cx| match run(window, &output, &filter, cx).await {
            Ok(count) => {
                println!("SUPERSOLID_LATENCY_BENCH interactions={count}");
                cx.update(|cx| cx.quit());
            }
            Err(error) => {
                eprintln!("SUPERSOLID_LATENCY_BENCH_FAIL: {error:#}");
                crate::smoke::exit_after_failure(window, cx);
            }
        },
    )
    .detach();
}

async fn run(
    window: WindowHandle<Studio>,
    output: &Path,
    filter: &[String],
    cx: &mut AsyncApp,
) -> Result<usize> {
    crate::ui::tokens::set_reduced_motion(true);
    let handle: AnyWindowHandle = window.into();
    let dirty = Rc::new(Cell::new(true));
    let entity = window.update(cx, |_, _, cx| cx.entity())?;
    let observer = {
        let dirty = dirty.clone();
        cx.update(|cx| cx.observe(&entity, move |_, _| dirty.set(true)))
    };
    let wanted = |name: &str| filter.is_empty() || filter.iter().any(|f| name.contains(f.as_str()));
    let load_before = load_average();
    let mut outcomes = Vec::new();
    let mut triangles = Vec::new();
    for (scene_name, build) in SCENES {
        let interactions: Vec<_> = INTERACTIONS
            .iter()
            .filter(|i| wanted(&format!("{scene_name}/{}", i.name)))
            .collect();
        if interactions.is_empty() {
            continue;
        }
        window.update(cx, |s, w, cx| {
            let (scene, subject) = build();
            s.scene = scene;
            s.select_objects([subject].into_iter().collect(), Some(subject));
            w.focus(&s.focus, cx);
            s.invalidate(true, cx);
        })?;
        settle(window, handle, cx).await?;
        let base = window.update(cx, |s, _, _| (s.scene.clone(), s.selected))?;
        triangles.push((*scene_name, triangle_count(&base.0), base.0.objects.len()));
        for interaction in interactions {
            let drive = window.update(cx, |s, w, cx| (interaction.setup)(s, w, cx))?;
            let Some(drive) = drive else {
                println!("{scene_name}/{}: not applicable", interaction.name);
                reset(window, &base, cx)?;
                settle(window, handle, cx).await?;
                continue;
            };
            settle(window, handle, cx).await?;
            dirty.set(false);
            let mut outcome = measure(window, handle, drive, &dirty, cx).await?;
            outcome.scene = scene_name;
            outcome.interaction = interaction.name;
            println!("{}", outcome.line());
            outcomes.push(outcome);
            reset(window, &base, cx)?;
            settle(window, handle, cx).await?;
        }
    }
    drop(observer);
    ensure!(!outcomes.is_empty(), "no interaction matched {filter:?}");
    let device = window.update(cx, |s, w, _| {
        s.dirty = false;
        format!(
            "{} at {}x{} pixels, scale {}",
            s.device_name,
            s.settings.width,
            s.settings.height,
            w.scale_factor()
        )
    })?;
    let json = report(
        &outcomes,
        &triangles,
        &device,
        &load_before,
        &load_average(),
    );
    if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(output, json).with_context(|| format!("writing {}", output.display()))?;
    Ok(outcomes.len())
}

/// Draws the window as its display link would, and returns how long it took.
fn draw(handle: AnyWindowHandle, cx: &mut AsyncApp) -> Result<Duration> {
    let started = Instant::now();
    handle.update(cx, |_, window, cx| window.draw(cx).clear(cx))?;
    Ok(started.elapsed())
}

/// Waits until the kernel and the renderer have nothing left to do and the
/// window shows their results.
async fn settle(
    window: WindowHandle<Studio>,
    handle: AnyWindowHandle,
    cx: &mut AsyncApp,
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut quiet = 0;
    while quiet < 3 {
        draw(handle, cx)?;
        cx.background_executor()
            .timer(Duration::from_millis(40))
            .await;
        let ready = window.update(cx, |s, _, _| {
            s.cad_idle() && s.frame_generation == s.generation && s.samples > 0
        })?;
        quiet = if ready { quiet + 1 } else { 0 };
        ensure!(
            Instant::now() < deadline,
            "the viewport did not settle: {}",
            window.update(cx, |s, _, _| s
                .render_error
                .clone()
                .unwrap_or(s.status.clone()))?
        );
    }
    Ok(())
}

/// Back to the scene as loaded, with no tool, drag or mode left over.
fn reset(
    window: WindowHandle<Studio>,
    base: &(Scene, Option<u64>),
    cx: &mut AsyncApp,
) -> Result<()> {
    window.update(cx, |s, w, cx| {
        if s.is_drawing() {
            s.execute(Command::Draw(DrawCommand::Finish), w, cx);
        }
        s.cancel_cad_tool(cx);
        s.reset_cad_tools();
        s.transform_drag = None;
        s.navigation = None;
        s.finish_panel_drag(cx);
        s.active_field = None;
        if s.edit_mode != EditMode::Object {
            s.execute(Command::SetEditMode(EditMode::Object), w, cx);
        }
        s.settings.mode = RenderMode::MaterialPreview;
        s.tool = Tool::Select;
        s.scene = base.0.clone();
        s.select_objects(base.1.into_iter().collect(), base.1);
        s.dirty = false;
        s.invalidate(true, cx);
    })
}

/// Yields to the main thread's other tasks until `at`, without sleeping past it.
pub(crate) async fn until(at: Instant, cx: &AsyncApp) {
    loop {
        let left = at.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        if left > Duration::from_millis(3) {
            cx.background_executor()
                .timer(left - Duration::from_millis(2))
                .await;
        } else {
            let mut yielded = false;
            std::future::poll_fn(|task| {
                if std::mem::replace(&mut yielded, true) {
                    std::task::Poll::Ready(())
                } else {
                    task.waker().wake_by_ref();
                    std::task::Poll::Pending
                }
            })
            .await;
        }
    }
}

/// An input whose result has not been drawn yet.
struct Waiting {
    index: usize,
    at: Instant,
    /// The refresh its result is due on.
    due: u64,
    need: Need,
}

enum Need {
    Draw,
    Generation(u64),
    Value,
}

async fn measure(
    window: WindowHandle<Studio>,
    handle: AnyWindowHandle,
    mut drive: Drive,
    dirty: &Cell<bool>,
    cx: &mut AsyncApp,
) -> Result<Outcome> {
    let dispatch = |inputs: Vec<PlatformInput>, cx: &mut AsyncApp| -> Result<()> {
        for input in inputs {
            handle.update(cx, |_, window, cx| {
                window.dispatch_event(input, cx);
            })?;
        }
        Ok(())
    };
    dispatch(std::mem::take(&mut drive.press), cx)?;
    draw(handle, cx)?;
    let total = WARM_UP + INPUTS;
    let mut outcome = Outcome::default();
    let mut waiting: Vec<Waiting> = Vec::new();
    // CAD drags: the value each input asked for, and the generation that
    // first submitted a solid with it.
    let mut wanted: Vec<(u64, usize)> = Vec::new();
    let mut solids: Vec<(usize, u64)> = Vec::new();
    let mut last_frame = 0;
    // The newest generation on screen in a picture of its own.
    let mut pictured = 0;
    let start = Instant::now() + PERIOD * 2;
    let refresh = |k: u64| start + PERIOD * k as u32;
    let hardware = |i: usize| start + PERIOD.mul_f64(i as f64 + PHASES[i % PHASES.len()]);
    let mut next_input = 0;
    let mut tick = 0u64;
    loop {
        if let Shows::Solid { shown, .. } = drive.shows {
            // Results arrive between events too; the generation current when
            // one is first seen is the frame that will show it.
            let (value, generation) = window.update(cx, |s, _, _| (shown(s), s.generation))?;
            if let Some(&(_, index)) = wanted.iter().rev().find(|(v, _)| *v == value)
                && solids.last().is_none_or(|(last, _)| index > *last)
            {
                solids.push((index, generation));
            }
        }
        if next_input < total && hardware(next_input) < refresh(tick) {
            until(hardware(next_input), cx).await;
            let now = Instant::now();
            let mut index = next_input;
            while drive.coalesces && index + 1 < total && hardware(index + 1) <= now {
                index += 1;
                outcome.coalesced += 1;
            }
            next_input = index + 1;
            let before = window.update(cx, |s, _, _| s.generation)?;
            let started = Instant::now();
            dispatch((drive.input)(index), cx)?;
            let event = started.elapsed();
            if index >= WARM_UP {
                outcome.event.push(ms(event));
            }
            let (generation, value) = window.update(cx, |s, _, _| {
                let value = match drive.shows {
                    Shows::Solid { wanted, .. } => wanted(s),
                    _ => 0,
                };
                (s.generation, value)
            })?;
            let at = hardware(index);
            let need = match drive.shows {
                Shows::Viewport if generation != before => Need::Generation(generation),
                // The value snapped to what it was: already on screen or
                // awaited by an earlier input.
                Shows::Solid { .. } if wanted.last().is_some_and(|(v, _)| *v == value) => {
                    outcome.unchanged += 1;
                    continue;
                }
                Shows::Solid { .. } => {
                    wanted.push((value, index));
                    Need::Value
                }
                // Nothing changed on screen, so there is nothing to wait for:
                // a pointer moving within one hovered face, say.
                _ if !dirty.get() => {
                    outcome.unchanged += 1;
                    continue;
                }
                _ => Need::Draw,
            };
            waiting.push(Waiting {
                index,
                at,
                due: refresh_after(at, start) + 1,
                need,
            });
            continue;
        }
        until(refresh(tick), cx).await;
        // A display link does not queue refreshes missed by a busy main thread.
        while refresh(tick + 1) <= Instant::now() {
            tick += 1;
        }
        tick += 1;
        let mut drawn = None;
        if dirty.replace(false) {
            let took = draw(handle, cx)?;
            drawn = Some(Instant::now());
            if next_input > WARM_UP {
                let waited = window.update(cx, |s, _, _| s.pacing.waited)?;
                outcome.draw.push(ms(took.saturating_sub(waited)));
                outcome.wait.push(ms(waited));
            }
        }
        let (painted, frame) = window.update(cx, |s, _, _| {
            (
                s.painted_generation.get(),
                s.frame
                    .as_ref()
                    .map(|f| (f.elapsed_ms, f.gpu_ms, f.width(), f.reused)),
            )
        })?;
        if painted != last_frame {
            last_frame = painted;
            if let Some((elapsed, gpu, width, reused)) = frame {
                if !reused {
                    pictured = painted;
                }
                if next_input > WARM_UP {
                    outcome.frames += 1;
                    if reused {
                        outcome.repeated += 1;
                    } else {
                        outcome.render.push(elapsed);
                        outcome.gpu.extend(gpu);
                        outcome.width.push(f64::from(width));
                    }
                }
            }
        }
        if let Some(end) = drawn {
            waiting.retain(|input| {
                let visible = match input.need {
                    Need::Draw => true,
                    Need::Generation(generation) => pictured >= generation,
                    Need::Value => solids.iter().any(|(index, generation)| {
                        *index >= input.index && pictured >= *generation
                    }),
                };
                if visible {
                    let latency = ms(end.saturating_duration_since(input.at));
                    if input.index == 0 {
                        outcome.first_ms = latency;
                    }
                    if input.index >= WARM_UP {
                        outcome.latency.push(latency);
                        let refresh = refresh_after(end, start);
                        outcome.late.push(refresh.saturating_sub(input.due) as f64);
                    }
                }
                !visible
            });
        }
        if next_input >= total && waiting.is_empty() {
            break;
        }
        if tick > total as u64 + DRAIN {
            outcome.unfinished = waiting.iter().filter(|w| w.index >= WARM_UP).count();
            break;
        }
    }
    outcome.measured = outcome.latency.len();
    let released = Instant::now();
    dispatch(std::mem::take(&mut drive.release), cx)?;
    if matches!(drive.shows, Shows::Solid { .. }) {
        // How long the exact solid takes once the drag ends.
        let deadline = released + Duration::from_secs(60);
        loop {
            draw(handle, cx)?;
            let done = window.update(cx, |s, _, _| {
                s.cad_idle() && s.painted_generation.get() == s.generation
            })?;
            if done {
                outcome.settle_ms = Some(ms(released.elapsed()));
                break;
            }
            ensure!(Instant::now() < deadline, "the kernel did not finish");
            cx.background_executor()
                .timer(Duration::from_millis(2))
                .await;
        }
    }
    Ok(outcome)
}

/// The first refresh at or after `at`.
pub(crate) fn refresh_after(at: Instant, start: Instant) -> u64 {
    let since = at.saturating_duration_since(start).as_nanos();
    since.div_ceil(PERIOD.as_nanos()) as u64
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// Median, 95th percentile and worst.
fn spread(values: &[f64]) -> Option<[f64; 3]> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let at = |q: f64| sorted[((sorted.len() - 1) as f64 * q).round() as usize];
    Some([at(0.5), at(0.95), at(1.0)])
}

pub(crate) fn load_average() -> String {
    #[cfg(target_os = "macos")]
    let read = std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", "vm.loadavg"])
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok());
    #[cfg(not(target_os = "macos"))]
    let read = std::fs::read_to_string("/proc/loadavg").ok();
    read.unwrap_or_default()
        .split_whitespace()
        .filter(|word| word.parse::<f64>().is_ok())
        .take(3)
        .collect::<Vec<_>>()
        .join(" ")
}

impl Outcome {
    /// One line for the terminal.
    fn line(&self) -> String {
        let show = |values: &[f64]| {
            spread(values).map_or("-".into(), |[a, b, c]| format!("{a:.1}/{b:.1}/{c:.1}"))
        };
        let mut line = format!(
            "{:<12} {:<16} late {:<13} latency {:<18} event {:<12} draw {:<14} wait {:<11} render {:<16} gpu {:<14} first {:.1}",
            self.scene,
            self.interaction,
            show(&self.late),
            show(&self.latency),
            show(&self.event),
            show(&self.draw),
            show(&self.wait),
            show(&self.render),
            show(&self.gpu),
            self.first_ms,
        );
        if let Some([width, ..]) = spread(&self.width) {
            let _ = write!(line, " width {width:.0}");
        }
        if self.frames > 0 {
            let _ = write!(line, " frames {}", self.frames);
        }
        if self.repeated > 0 {
            let _ = write!(line, " of them repeated {}", self.repeated);
        }
        if self.coalesced > 0 {
            let _ = write!(line, " coalesced {}", self.coalesced);
        }
        if self.unchanged > 0 {
            let _ = write!(line, " unchanged {}", self.unchanged);
        }
        if self.unfinished > 0 {
            let _ = write!(line, " never shown {}", self.unfinished);
        }
        if let Some(settle) = self.settle_ms {
            let _ = write!(line, " exact after release {settle:.0}");
        }
        line
    }

    fn json(&self) -> String {
        let show = |values: &[f64]| {
            spread(values).map_or("null".into(), |[median, p95, worst]| {
                format!("{{\"median\": {median:.3}, \"p95\": {p95:.3}, \"worst\": {worst:.3}}}")
            })
        };
        format!(
            "    {{\"scene\": \"{}\", \"interaction\": \"{}\", \"inputs\": {}, \"coalesced\": {}, \"unchanged\": {}, \
             \"never_shown\": {}, \"frames_painted\": {}, \"frames_repeated\": {}, \"frames_late\": {}, \"latency_ms\": {}, \"event_cpu_ms\": {}, \
             \"draw_cpu_ms\": {}, \"draw_waited_ms\": {}, \"render_worker_ms\": {}, \"gpu_ms\": {}, \
             \"render_width_px\": {}, \
             \"first_latency_ms\": {:.3}, \"exact_after_release_ms\": {}}}",
            self.scene,
            self.interaction,
            self.measured,
            self.coalesced,
            self.unchanged,
            self.unfinished,
            self.frames,
            self.repeated,
            show(&self.late),
            show(&self.latency),
            show(&self.event),
            show(&self.draw),
            show(&self.wait),
            show(&self.render),
            show(&self.gpu),
            spread(&self.width).map_or("null".into(), |[width, ..]| format!("{width:.0}")),
            self.first_ms,
            self.settle_ms
                .map_or("null".into(), |settle| format!("{settle:.1}")),
        )
    }
}

fn report(
    outcomes: &[Outcome],
    scenes: &[(&'static str, usize, usize)],
    device: &str,
    load_before: &str,
    load_after: &str,
) -> String {
    let scenes: Vec<String> = scenes
        .iter()
        .map(|(name, triangles, objects)| {
            format!(
                "    {{\"name\": \"{name}\", \"triangles\": {triangles}, \"objects\": {objects}}}"
            )
        })
        .collect();
    let rows: Vec<String> = outcomes.iter().map(Outcome::json).collect();
    let device = device.replace(['"', '\\'], "'");
    // The profile's name is not visible to the program; the caller labels it.
    let profile = std::env::var("SUPERSOLID_BENCH_PROFILE")
        .unwrap_or_else(|_| "unlabelled".into())
        .replace(['"', '\\'], "'");
    format!(
        "{{\n  \"refresh_ms\": {:.3},\n  \"profile\": \"{profile}\",\n  \"debug_assertions\": {},\n  \
         \"device\": \"{device}\",\n  \"load_average_before\": \"{load_before}\",\n  \
         \"load_average_after\": \"{load_after}\",\n  \"scenes\": [\n{}\n  ],\n  \"interactions\": [\n{}\n  ]\n}}\n",
        ms(PERIOD),
        cfg!(debug_assertions),
        scenes.join(",\n"),
        rows.join(",\n"),
    )
}

// Scenes. Each has the startup scene's CAD part and a sketch, so every
// interaction runs in every scene; the subject is what transforms move.

type Build = fn() -> (Scene, u64);

const SCENES: &[(&str, Build)] = &[
    ("cad-part", || {
        let scene = with_sketch(crate::startup::studio_scene());
        let part = part_object(&scene).expect("the startup scene has a part");
        (scene, part)
    }),
    ("200-objects", || {
        let mut scene = with_sketch(crate::startup::studio_scene());
        let shapes = [Primitive::Cube, Primitive::Sphere, Primitive::Torus];
        let mut subject = 0;
        for index in 0..200 {
            let id = scene.add(shapes[index % shapes.len()]);
            let object = scene.object_mut(id).expect("just added");
            object.transform.translation = Vec3::new(
                (index % 20) as f32 * 0.9 - 8.5,
                0.3 + (index / 20 % 2) as f32 * 0.7,
                (index / 20) as f32 * -0.9 - 3.0,
            );
            object.transform.scale = Vec3::splat(0.3);
            if index == 5 {
                subject = id;
            }
        }
        (scene, subject)
    }),
    ("mesh-500k", || {
        let mut scene = with_sketch(crate::startup::studio_scene());
        let id = scene.add(Primitive::Cube);
        *scene.object_mesh_mut(id).expect("a mesh object") = bumpy_sphere(512, 520);
        let object = scene.object_mut(id).expect("just added");
        object.name = "Scan".into();
        object.transform.translation = Vec3::new(-2.0, 1.1, -1.4);
        object.transform.scale = Vec3::splat(0.9);
        (scene, id)
    }),
];

/// A closed quad sphere with ripples: `rings * segments * 2` triangles or so.
fn bumpy_sphere(rings: u32, segments: u32) -> Mesh {
    use std::f32::consts::{PI, TAU};
    let mut mesh = Mesh::default();
    for ring in 1..rings {
        let polar = PI * ring as f32 / rings as f32;
        for segment in 0..segments {
            let around = TAU * segment as f32 / segments as f32;
            let radius = 1.0 + 0.02 * (around * 24.0).sin() * (polar * 18.0).sin();
            mesh.positions.push(
                Vec3::new(
                    polar.sin() * around.cos(),
                    polar.cos(),
                    polar.sin() * around.sin(),
                ) * radius,
            );
        }
    }
    let top = mesh.positions.len() as u32;
    mesh.positions.extend([Vec3::Y, Vec3::NEG_Y]);
    let vertex = |ring: u32, segment: u32| ring * segments + segment % segments;
    for segment in 0..segments {
        mesh.faces
            .push(vec![top, vertex(0, segment + 1), vertex(0, segment)]);
        for ring in 0..rings - 2 {
            mesh.faces.push(vec![
                vertex(ring, segment),
                vertex(ring, segment + 1),
                vertex(ring + 1, segment + 1),
                vertex(ring + 1, segment),
            ]);
        }
        mesh.faces.push(vec![
            top + 1,
            vertex(rings - 2, segment),
            vertex(rings - 2, segment + 1),
        ]);
    }
    mesh
}

/// Adds a rectangle sketch on the ground in front of the plinth.
fn with_sketch(mut scene: Scene) -> Scene {
    let mut sketch = Sketch::new(SketchPlane::ground());
    let corners = [(1.0, -2.0), (2.2, -2.0), (2.2, -1.2), (1.0, -1.2)];
    sketch.entities = (0..4)
        .map(|i| {
            let ((ax, ay), (bx, by)) = (corners[i], corners[(i + 1) % 4]);
            SketchCurve::Line {
                start: Vec2::new(ax, ay),
                end: Vec2::new(bx, by),
            }
            .into()
        })
        .collect();
    scene
        .add_sketch("Bench sketch", sketch)
        .expect("a valid sketch");
    scene
}

/// Triangles the renderer draws for the scene's visible objects.
fn triangle_count(scene: &Scene) -> usize {
    scene
        .objects
        .iter()
        .filter(|object| scene.is_effectively_visible(object.id))
        .filter_map(|object| scene.object_mesh(object.id))
        .flat_map(|mesh| &mesh.faces)
        .map(|face| face.len() - 2)
        .sum()
}

fn part_object(scene: &Scene) -> Option<u64> {
    scene.objects.iter().find(|o| o.is_part()).map(|o| o.id)
}

fn sketch_object(scene: &Scene) -> Option<u64> {
    let is_sketch = |o: &&supersolid_core::Object| matches!(o.data, ObjectData::Sketch { .. });
    scene.objects.iter().find(is_sketch).map(|o| o.id)
}

// Interactions.

const INTERACTIONS: &[Interaction] = &[
    Interaction {
        name: "orbit",
        setup: |s, _, _| scroll(s, Modifiers::default()),
    },
    Interaction {
        name: "pan",
        setup: |s, _, _| scroll(s, Modifiers::shift()),
    },
    Interaction {
        name: "zoom",
        setup: |s, _, _| scroll(s, Modifiers::control()),
    },
    Interaction {
        name: "orbit-solid",
        setup: |s, _, cx| in_mode(s, RenderMode::Solid, cx),
    },
    Interaction {
        name: "orbit-rendered",
        setup: |s, _, cx| in_mode(s, RenderMode::Rendered, cx),
    },
    Interaction {
        name: "hover",
        setup: |s, _, cx| {
            s.start_push_pull(cx);
            let part = part_object(&s.scene)?;
            let spots = spots(s, |hit| hit == part);
            let (from, to) = (*spots.first()?, *spots.last()?);
            Some(Drive {
                shows: Shows::Overlay,
                press: vec![],
                input: Box::new(move |i| {
                    vec![moved(from.lerp(to, swing(i, 40.0) * 0.5 + 0.5), None)]
                }),
                release: vec![],
                coalesces: true,
            })
        },
    },
    Interaction {
        name: "select",
        setup: |s, _, _| {
            // One spot on each object that can be clicked, up to eight.
            let mut seen = std::collections::BTreeSet::new();
            let mut targets = Vec::new();
            for (at, object) in picks(s) {
                if seen.insert(object) && targets.len() < 8 {
                    targets.push(at);
                }
            }
            (targets.len() >= 2).then(|| Drive {
                shows: Shows::Viewport,
                press: vec![],
                input: Box::new(move |i| {
                    let at = targets[i % targets.len()];
                    vec![pressed(at), released(at)]
                }),
                release: vec![],
                coalesces: false,
            })
        },
    },
    Interaction {
        name: "move-object",
        setup: |s, _, cx| {
            let center = center(s);
            s.last_mouse = center;
            s.start_transform(Tool::Move, None, true, cx);
            Some(Drive {
                shows: Shows::Viewport,
                press: vec![],
                input: Box::new(move |i| {
                    let offset = Vec2::new(swing(i, 60.0), swing(i + 20, 80.0)) * 90.0;
                    vec![moved(center + offset, None)]
                }),
                release: vec![],
                coalesces: true,
            })
        },
    },
    Interaction {
        name: "number-field",
        setup: |s, w, cx| {
            let origin = point(px(1300.), px(400.));
            s.begin_scrub(
                Field::Translation(0),
                &MouseDownEvent {
                    button: MouseButton::Left,
                    position: origin,
                    click_count: 1,
                    ..Default::default()
                },
                w,
                cx,
            );
            Some(Drive {
                shows: Shows::Viewport,
                press: vec![],
                input: Box::new(|i| {
                    let at = Vec2::new(1300. + 45. + swing(i, 60.0) * 40.0, 400.);
                    vec![moved(at, Some(MouseButton::Left))]
                }),
                release: vec![released(Vec2::new(1345., 400.))],
                coalesces: true,
            })
        },
    },
    Interaction {
        name: "tool-switch",
        setup: |_, _, _| {
            Some(Drive {
                shows: Shows::Overlay,
                press: vec![],
                // The two CAD tools, whose keys do not start a modal drag.
                input: Box::new(|_| {
                    vec![PlatformInput::KeyDown(KeyDownEvent {
                        keystroke: Keystroke::parse("p").expect("a key"),
                        is_held: false,
                        prefer_character_input: false,
                    })]
                }),
                release: vec![],
                coalesces: false,
            })
        },
    },
    Interaction {
        name: "sketch-cursor",
        setup: |s, w, cx| {
            s.execute(Command::Draw(DrawCommand::NewGroundSketch), w, cx);
            s.execute(Command::Draw(DrawCommand::Tool(DrawTool::Line)), w, cx);
            let center = center(s);
            Some(Drive {
                shows: Shows::Overlay,
                press: vec![pressed(center), released(center)],
                input: Box::new(move |i| {
                    let offset = Vec2::new(swing(i, 50.0), swing(i + 12, 70.0)) * 120.0;
                    vec![moved(center + offset, None)]
                }),
                release: vec![],
                coalesces: true,
            })
        },
    },
    Interaction {
        name: "push-pull-ghost",
        setup: |s, _, cx| push_pull(s, Shows::Overlay, cx),
    },
    Interaction {
        name: "extrude-ghost",
        setup: |s, w, cx| extrude(s, Shows::Overlay, w, cx),
    },
    Interaction {
        name: "push-pull-drag",
        setup: |s, _, cx| push_pull(s, CANDIDATE, cx),
    },
    Interaction {
        name: "extrude-drag",
        setup: |s, w, cx| extrude(s, CANDIDATE, w, cx),
    },
    Interaction {
        name: "feature-drag",
        setup: |s, w, cx| {
            let part = part_object(&s.scene)?;
            s.select_objects([part].into_iter().collect(), Some(part));
            let features: Vec<u64> = s
                .scene
                .object_part(part)?
                .features
                .iter()
                .filter(|f| matches!(f.kind, FeatureKind::Extrude(_)))
                .map(|f| f.id)
                .collect();
            let bounds = s.bounds.get();
            let (base, tip) = features.into_iter().find_map(|feature| {
                s.execute(Command::Timeline(TimelineCommand::Select(feature)), w, cx);
                s.feature_arrow_screen()
                    .filter(|(a, b)| bounds.contains(&at(*a)) && bounds.contains(&at(*b)))
            })?;
            let direction = (tip - base).try_normalize()?;
            let grab = base.lerp(tip, 0.6);
            Some(Drive {
                shows: Shows::Solid {
                    wanted: |s| edited_part(s).map_or(0, |part| part.stamp),
                    shown: |s| {
                        let Some(part) = edited_part(s) else {
                            return 0;
                        };
                        if s.scene_snapshot.shows.contains(&(part.id, part.stamp)) {
                            return part.stamp;
                        }
                        part.evaluated.as_ref().map_or(0, |e| e.stamp)
                    },
                },
                press: vec![moved(grab, None), pressed(grab)],
                input: Box::new(move |i| {
                    let travel = 14.0 + swing(i, 90.0) * 8.0;
                    vec![moved(grab + direction * travel, Some(MouseButton::Left))]
                }),
                release: vec![released(grab + direction * 14.0)],
                coalesces: true,
            })
        },
    },
];

/// The solid under a tool's drag, not only its ghost.
const CANDIDATE: Shows = Shows::Solid {
    wanted: |s| match s.cad_tool.tool.as_ref() {
        Some(CadTool::Sketch(tool)) => {
            let mut scene = s.scene.clone();
            let applied = tool.build_into(&mut scene).ok();
            applied
                .and_then(|applied| scene.part(applied.part))
                .map_or(0, |part| part.stamp)
        }
        Some(CadTool::PushPull(_)) => {
            let (parts, _) = s.push_pull_candidates();
            parts.last().map_or(0, |part| part.stamp)
        }
        _ => 0,
    },
    shown: |s| s.scene_snapshot.candidate.unwrap_or(0),
};

fn edited_part(s: &Studio) -> Option<&supersolid_core::PartData> {
    s.scene.object_part(part_object(&s.scene)?)
}

/// Drags the first flat part face a pointer can reach.
fn push_pull(s: &mut Studio, shows: Shows, cx: &mut Context<Studio>) -> Option<Drive> {
    s.start_push_pull(cx);
    let part = part_object(&s.scene)?;
    let (grab, face) = spots(s, |hit| hit == part).into_iter().find_map(|at| {
        let face = s.pick_face(at, None).filter(|f| f.planar)?;
        Some((at, face))
    })?;
    let ahead = s.world_to_screen(face.point + face.normal * 0.1)?;
    let direction = (ahead - s.world_to_screen(face.point)?).try_normalize()?;
    Some(Drive {
        shows,
        press: vec![moved(grab, None), pressed(grab)],
        input: Box::new(move |i| {
            let travel = 24.0 + swing(i, 90.0) * 16.0;
            vec![dragged_freely(grab + direction * travel)]
        }),
        release: vec![released(grab + direction * 24.0)],
        coalesces: true,
    })
}

/// Drags the bench sketch's region with the Extrude tool.
fn extrude(
    s: &mut Studio,
    shows: Shows,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> Option<Drive> {
    let sketch = sketch_object(&s.scene)?;
    s.select_objects([sketch].into_iter().collect(), Some(sketch));
    s.execute(Command::CadTool(ToolCommand::Extrude), window, cx);
    let Some(CadTool::Sketch(tool)) = s.cad_tool.tool.as_ref() else {
        return None;
    };
    let inside = tool.anchor();
    let grab = s.world_to_screen(inside)?;
    let ahead = s.world_to_screen(inside + Vec3::Y * 0.1)?;
    let direction = (ahead - grab).try_normalize()?;
    Some(Drive {
        shows,
        press: vec![moved(grab, None), pressed(grab)],
        input: Box::new(move |i| {
            let travel = 60.0 + swing(i, 90.0) * 40.0;
            vec![dragged_freely(grab + direction * travel)]
        }),
        release: vec![released(grab + direction * 60.0)],
        coalesces: true,
    })
}

fn in_mode(s: &mut Studio, mode: RenderMode, cx: &mut Context<Studio>) -> Option<Drive> {
    s.settings.mode = mode;
    s.invalidate(false, cx);
    scroll(s, Modifiers::default())
}

/// A trackpad scroll over the viewport: orbit, or pan or zoom by modifier.
fn scroll(s: &Studio, modifiers: Modifiers) -> Option<Drive> {
    let position = at(center(s));
    Some(Drive {
        shows: Shows::Viewport,
        press: vec![],
        input: Box::new(move |i| {
            let delta = Vec2::new(swing(i, 70.0), swing(i + 15, 90.0)) * 6.0;
            vec![PlatformInput::Scroll(ScrollEvent {
                position,
                delta: ScrollDelta::Pixels(at(delta)),
                modifiers,
                ..Default::default()
            })]
        }),
        release: vec![],
        coalesces: true,
    })
}

/// A smooth back-and-forth between -1 and 1 that never repeats a value on
/// neighbouring inputs.
fn swing(index: usize, period: f32) -> f32 {
    ((index as f32 + 0.37) / period * std::f32::consts::TAU).sin()
}

fn center(s: &Studio) -> Vec2 {
    crate::viewport::mouse_point(s.bounds.get().center())
}

/// Screen positions in the viewport's middle and the object under each.
fn picks(s: &Studio) -> Vec<(Vec2, u64)> {
    let bounds = s.bounds.get();
    let origin = crate::viewport::mouse_point(bounds.origin);
    let extent = Vec2::new(bounds.size.width.into(), bounds.size.height.into());
    let index = s.pick_index(None);
    let mut found = Vec::new();
    for y in 0..30 {
        for x in 0..40 {
            let uv = Vec2::new(0.15 + x as f32 / 40.0 * 0.7, 0.15 + y as f32 / 30.0 * 0.7);
            let at = origin + extent * uv;
            if let Some(hit) = s.tool_ray(at).and_then(|ray| index.pick(ray)) {
                found.push((at, hit.object));
            }
        }
    }
    found
}

fn spots(s: &Studio, wanted: impl Fn(u64) -> bool) -> Vec<Vec2> {
    picks(s)
        .into_iter()
        .filter(|(_, object)| wanted(*object))
        .map(|(at, _)| at)
        .collect()
}

fn at(position: Vec2) -> gpui::Point<gpui::Pixels> {
    point(px(position.x), px(position.y))
}

fn moved(position: Vec2, pressed_button: Option<MouseButton>) -> PlatformInput {
    PlatformInput::MouseMove(MouseMoveEvent {
        position: at(position),
        pressed_button,
        ..Default::default()
    })
}

/// A drag with the key held that turns snapping off, so that every input asks
/// for a new solid.
fn dragged_freely(position: Vec2) -> PlatformInput {
    PlatformInput::MouseMove(MouseMoveEvent {
        position: at(position),
        pressed_button: Some(MouseButton::Left),
        modifiers: Modifiers {
            platform: true,
            ..Default::default()
        },
    })
}

fn pressed(position: Vec2) -> PlatformInput {
    PlatformInput::MouseDown(MouseDownEvent {
        button: MouseButton::Left,
        position: at(position),
        click_count: 1,
        ..Default::default()
    })
}

fn released(position: Vec2) -> PlatformInput {
    PlatformInput::MouseUp(MouseUpEvent {
        button: MouseButton::Left,
        position: at(position),
        click_count: 1,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_are_due_on_the_refresh_after_the_next_tick() {
        let start = Instant::now();
        // An input a third into interval 4 is handled by the draw at tick 5,
        // which is on time while it ends before tick 6.
        let input = start + PERIOD.mul_f64(4.33);
        let due = refresh_after(input, start) + 1;
        assert_eq!(due, 6);
        assert_eq!(refresh_after(start + PERIOD.mul_f64(5.9), start), due);
        assert_eq!(refresh_after(start + PERIOD.mul_f64(6.1), start) - due, 1);
    }

    #[test]
    fn spreads_report_median_p95_and_worst() {
        let values: Vec<f64> = (1..=101).rev().map(f64::from).collect();
        assert_eq!(spread(&values), Some([51.0, 96.0, 101.0]));
        assert_eq!(spread(&[]), None);
    }

    #[test]
    fn bench_scenes_are_valid_and_as_large_as_their_names() {
        for (name, build) in SCENES {
            let (scene, subject) = build();
            scene.validate().unwrap();
            assert!(scene.object(subject).is_some(), "{name}");
            assert!(part_object(&scene).is_some() && sketch_object(&scene).is_some());
            match *name {
                "200-objects" => assert!(scene.objects.len() > 200),
                "mesh-500k" => assert!(triangle_count(&scene) > 500_000),
                _ => {}
            }
        }
    }

    #[test]
    fn reports_are_json_with_null_for_missing_series() {
        let outcome = Outcome {
            scene: "cad-part",
            interaction: "orbit",
            late: vec![0.0, 1.0],
            ..Default::default()
        };
        let text = report(&[outcome], &[("cad-part", 12, 3)], "a \"GPU\"", "1", "2");
        assert!(text.contains("\"frames_late\": {\"median\": 1.000"));
        assert!(text.contains("\"gpu_ms\": null"));
        assert!(text.contains("a 'GPU'"));
    }
}
