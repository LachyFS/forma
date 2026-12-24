//! `--drive FOLDER`: the window worked by a script, as a person would.
//!
//! Commands come in on standard input, one per line, and each is answered on
//! standard output with one line of JSON. See docs/DRIVING.md.
//!
//! Every input is a real macOS event handed to the window's own view, so it
//! takes the way a trackpad or a keyboard takes: GPUI's reading of the event,
//! hit testing, focus, shortcuts, the menu bar and the app's handlers. Nothing
//! here calls a function of the Studio to do something, only to see whether it
//! is still busy.
//!
//! The window is never shown and never takes the keyboard. macOS stops the
//! display link of such a window and reports no presentation times, so the
//! refreshes are a virtual 120 Hz clock and the finished frames go into
//! textures of our own (vendor/gpui_platform_apple/src/driven.rs).
mod alert;
mod command;
pub(crate) mod dialogs;
mod look;
mod native;
mod watch;

use crate::app::Studio;
use crate::latency::{PERIOD, load_average, refresh_after, until};
use crate::theme::Theme;
use anyhow::{Context as _, Result, bail, ensure};
use command::{Button, Command, Modifiers};
use gpui::{ActivationPolicy, App, AsyncApp, WindowHandle, rgb};
use gpui_platform_apple::metal_renderer::driven;
use native::{Mouse, Native, Phase};
use serde_json::{Value, json};
use std::{
    io::{BufRead as _, Write as _},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use watch::{Shown, View, Watch};

/// How long a press lasts, how far apart the clicks of a double click are and
/// how fast keys follow each other, in refreshes. A quick person's hand.
const HOLD: u32 = 6;
const BETWEEN_CLICKS: u32 = 8;
const KEY_DOWN: u32 = 3;
const BETWEEN_KEYS: u32 = 3;
/// How long a result is waited for before the answer says it did not come.
const GIVE_UP: Duration = Duration::from_millis(1500);
/// GPUI opens a tooltip after half a second; it needs a moment to be drawn.
const TOOLTIP: Duration = Duration::from_millis(650);
/// Without a command for this long, whoever started the app has gone.
const IDLE: Duration = Duration::from_secs(300);
/// Where in the interval between two refreshes the inputs of a drag fall: a
/// hand knows nothing of the display's clock.
const PHASES: [f64; 5] = [0.1, 0.5, 0.9, 0.3, 0.7];

/// What `--drive` and the options that belong to it say.
#[derive(Clone, Debug, PartialEq)]
pub struct DriveOptions {
    /// Where pictures go, and names without a folder in a file dialog.
    pub folder: PathBuf,
    /// The size of the window in points.
    pub size: (f32, f32),
    pub light: bool,
}

impl DriveOptions {
    /// Takes `--drive FOLDER`, `--size WIDTHxHEIGHT` and `--light` out of the
    /// arguments. `None` leaves them as they were: this is not a driven run.
    pub fn take(arguments: &mut Vec<String>) -> Result<Option<Self>> {
        let Some(at) = arguments.iter().position(|word| word == "--drive") else {
            return Ok(None);
        };
        ensure!(
            arguments
                .get(at + 1)
                .is_some_and(|folder| !folder.starts_with('-')),
            "--drive requires a folder for the pictures"
        );
        let folder = PathBuf::from(arguments.drain(at..at + 2).nth(1).unwrap_or_default());
        let mut size = (1512.0, 884.0);
        if let Some(at) = arguments.iter().position(|word| word == "--size") {
            let text = arguments
                .get(at + 1)
                .context("--size requires a size such as 1512x884")?;
            size = command::read_size(text)?;
            arguments.drain(at..at + 2);
        }
        let light = arguments
            .iter()
            .position(|word| word == "--light")
            .map(|at| arguments.remove(at))
            .is_some();
        Ok(Some(Self {
            folder,
            size,
            light,
        }))
    }

    /// Gets the process ready, before the application starts.
    pub fn prepare(&self) -> Result<()> {
        std::fs::create_dir_all(&self.folder)
            .with_context(|| format!("creating {}", self.folder.display()))?;
        if self.light {
            Theme::Paper
                .save(&self.theme_path())
                .context("choosing the light theme")?;
        }
        native::keep_to_ourselves();
        driven::begin();
        dialogs::take_over(&std::path::absolute(&self.folder)?);
        Ok(())
    }

    /// The person's own theme is neither read nor changed.
    pub(crate) fn theme_path(&self) -> PathBuf {
        self.folder.join("preferences/color-theme")
    }
}

/// Starts to listen, in the window that was opened for it.
pub(crate) fn start(window: WindowHandle<Studio>, options: DriveOptions, cx: &mut App) {
    // No icon in the Dock, and no way to end up in front.
    cx.set_activation_policy(ActivationPolicy::Accessory);
    cx.set_prompt_builder(alert::build);
    let (sender, lines) = async_channel::unbounded();
    let listening = std::thread::Builder::new()
        .name("script".into())
        .spawn(move || {
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                if sender.send_blocking(line).is_err() {
                    break;
                }
            }
        });
    cx.spawn(async move |cx| {
        let result = match listening {
            Ok(_) => run(window, &options, &lines, cx).await,
            Err(error) => Err(error.into()),
        };
        if let Err(error) = result {
            say(&json!({"ok": false, "error": format!("{error:#}"), "quitting": true}));
        }
        native::let_go();
        cx.update(|cx| cx.quit());
    })
    .detach();
}

/// One line of standard output. A reader that has gone is no reason to stop
/// in the middle of a command; the end of standard input is.
fn say(answer: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{answer}").and_then(|()| out.flush());
}

async fn run(
    window: WindowHandle<Studio>,
    options: &DriveOptions,
    lines: &async_channel::Receiver<String>,
    cx: &mut AsyncApp,
) -> Result<()> {
    let native = window.update(cx, |_, window, _| Native::new(window))??;
    native.act_as_key_window();
    let mut driver = Driver {
        window,
        native,
        cx,
        folder: std::path::absolute(&options.folder)?,
        start: Instant::now() + PERIOD,
        refresh: 0,
        watch: Watch::default(),
        trail: Vec::new(),
        held: None,
        shift_state: Modifiers::NONE,
        phase: 0,
        last_input: Instant::now(),
        last_move: None,
        freeze: Duration::ZERO,
        gave_up_on: None,
    };
    driver.pass(12).await?;
    let size = driver.native.size();
    say(&json!({
        "ready": true,
        "window": {"width": size.0, "height": size.1},
        "pixels_per_point": driver.scale()?,
        "pictures": driver.folder.display().to_string(),
        "clock": "virtual, 120 refreshes a second",
        "note": "The window is not on the screen, so macOS presents nothing and reports no presentation times. ms counts from the event to the first refresh of the virtual display at which the finished frame could be shown. On a real screen the Mac's own compositor can add up to one refresh. late means that it missed the second refresh after the event.",
        "mac_load": load_average(),
        "commands": command::HELP,
    }));
    let mut number = 0_u64;
    let mut heard = Instant::now();
    loop {
        let line = match lines.try_recv() {
            Ok(line) => line,
            Err(async_channel::TryRecvError::Closed) => return Ok(()),
            Err(async_channel::TryRecvError::Empty) => {
                ensure!(
                    heard.elapsed() < IDLE,
                    "no command came for {} seconds",
                    IDLE.as_secs()
                );
                driver.idle().await?;
                continue;
            }
        };
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        number += 1;
        let mut answer = json!({"n": number, "command": line.trim()});
        let command = Command::parse(&line);
        let quit = matches!(command, Ok(Command::Quit));
        let result = match command {
            Ok(command) => driver.obey(command).await,
            Err(error) => Err(error),
        };
        // Quit in the menu, or cmd-Q, ends the app as `quit` does.
        if !quit && driver.scale().is_err() {
            answer["ok"] = json!(true);
            answer["result"] = json!("the window has closed and the app ends");
            answer["quitting"] = json!(true);
            say(&answer);
            return Ok(());
        }
        match result {
            Ok(fields) => {
                answer["ok"] = json!(true);
                merge(&mut answer, fields);
            }
            Err(error) => {
                answer["ok"] = json!(false);
                answer["error"] = json!(format!("{error:#}"));
            }
        }
        if !quit {
            merge(&mut answer, driver.surroundings()?);
        }
        say(&answer);
        heard = Instant::now();
        if quit {
            return Ok(());
        }
    }
}

fn merge(into: &mut Value, fields: Value) {
    if let (Some(into), Value::Object(fields)) = (into.as_object_mut(), fields) {
        into.extend(fields);
    }
}

fn tenths(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

struct Driver<'a> {
    window: WindowHandle<Studio>,
    native: Native,
    cx: &'a mut AsyncApp,
    folder: PathBuf,
    /// Refresh `k` of the virtual display is at `start + k * PERIOD`.
    start: Instant,
    refresh: u64,
    watch: Watch,
    /// Where the pointer has been, the newest last.
    trail: Vec<(f32, f32)>,
    /// The mouse button that is down, with the keys held as it went down.
    held: Option<(Button, Modifiers)>,
    /// The modifier keys that are down.
    shift_state: Modifiers,
    phase: usize,
    last_input: Instant,
    last_move: Option<Instant>,
    /// The longest time the app drew nothing because it was busy.
    freeze: Duration,
    /// What the 3D view was asked for when it last took too long.
    gave_up_on: Option<u64>,
}

impl Driver<'_> {
    fn studio<R>(&mut self, read: impl FnOnce(&Studio) -> R) -> Result<R> {
        self.window
            .update(self.cx, |studio, _, _| read(studio))
            .context("the window is closed")
    }

    fn scale(&mut self) -> Result<f32> {
        self.window
            .update(self.cx, |_, window, _| window.scale_factor())
            .context("the window is closed")
    }

    fn view(&mut self) -> Result<View> {
        self.studio(|s| View {
            wanted: s.generation,
            painted: s.painted_generation.get(),
        })
    }

    fn at(&self, refresh: u64) -> Instant {
        self.start + PERIOD * refresh as u32
    }

    fn pointer(&self) -> (f32, f32) {
        self.trail.last().copied().unwrap_or((0.0, 0.0))
    }

    /// Waits for the next refresh and lets the window draw, as the display
    /// link does. Refreshes that passed while the app was busy are lost.
    async fn next(&mut self) -> Result<()> {
        until(self.at(self.refresh), self.cx).await;
        self.draw()
    }

    /// The same between commands, without the precise wait that keeps a
    /// processor core busy.
    async fn idle(&mut self) -> Result<()> {
        let left = self
            .at(self.refresh)
            .saturating_duration_since(Instant::now());
        self.cx
            .background_executor()
            .timer(left.max(Duration::from_millis(1)))
            .await;
        self.draw()
    }

    fn draw(&mut self) -> Result<()> {
        let due = self.at(self.refresh);
        let behind = Instant::now().saturating_duration_since(due);
        self.freeze = self.freeze.max(behind);
        self.refresh += (behind.as_nanos() / PERIOD.as_nanos()) as u64 + 1;
        let view = self.view()?;
        self.watch.before_drawing(view);
        self.native.refresh();
        self.take_frames()?;
        self.watch.after_refresh();
        Ok(())
    }

    fn take_frames(&mut self) -> Result<()> {
        let frames = driven::frames_after(self.watch.last_frame());
        let view = self.view()?;
        self.watch.frames(&frames, view);
        Ok(())
    }

    async fn pass(&mut self, refreshes: u32) -> Result<()> {
        for _ in 0..refreshes {
            self.next().await?;
        }
        Ok(())
    }

    /// Sends an event that happened at `at`, and notes that its result is
    /// awaited.
    fn send(
        &mut self,
        name: &'static str,
        at: Instant,
        event: impl FnOnce(&Native) -> Result<()>,
    ) -> Result<()> {
        let view = self.view()?;
        self.watch.input(name, at, view);
        self.last_input = at;
        event(&self.native)?;
        // GPUI draws at once after a key, without waiting for the refresh.
        let view = self.view()?;
        self.watch.before_drawing(view);
        self.take_frames()
    }

    /// The next moment for an input, at another place between two refreshes
    /// each time.
    fn next_moment(&mut self) -> Instant {
        self.phase += 1;
        let now = Instant::now().saturating_duration_since(self.start);
        let refresh = (now.as_nanos() / PERIOD.as_nanos()) as f64 + 1.0;
        self.start + PERIOD.mul_f64(refresh + PHASES[self.phase % PHASES.len()])
    }

    /// Lets refreshes pass until `at`, then waits the rest of the way.
    async fn reach(&mut self, at: Instant) -> Result<()> {
        while self.at(self.refresh) <= at {
            self.next().await?;
        }
        until(at, self.cx).await;
        Ok(())
    }

    /// Waits for what the inputs so far were to show.
    async fn results(&mut self) -> Result<Vec<Shown>> {
        let deadline = Instant::now() + GIVE_UP;
        while self.watch.is_waiting() && Instant::now() < deadline {
            self.next().await?;
        }
        let deadline = Instant::now() + GIVE_UP;
        loop {
            let frames = driven::frames_after(0);
            let finished = |number: u64| {
                frames
                    .iter()
                    .rev()
                    .find(|frame| frame.number == number)?
                    .finished
            };
            if let Some(results) = self.watch.results(self.start, finished) {
                if results.iter().any(|shown| shown.gave_up) {
                    self.gave_up_on = Some(self.view()?.wanted);
                }
                return Ok(results);
            }
            ensure!(
                Instant::now() < deadline,
                "the GPU did not finish a frame within a second"
            );
            self.next().await?;
        }
    }

    async fn set_modifiers(&mut self, modifiers: Modifiers) -> Result<()> {
        if self.shift_state != modifiers {
            self.shift_state = modifiers;
            self.native.modifiers(modifiers)?;
            self.pass(1).await?;
        }
        Ok(())
    }

    /// Moves the pointer there at once, as a hand that has arrived.
    fn point_at(&mut self, at: (f32, f32), when: Instant) -> Result<()> {
        let held = self.held;
        self.trail.push(at);
        if self.trail.len() > 256 {
            self.trail.remove(0);
        }
        let modifiers = self.shift_state;
        self.last_move = Some(when);
        match held {
            Some((button, _)) => self.send("move", when, |native| {
                native.mouse(Mouse::Dragged, at, button, modifiers, 1)
            }),
            None => self.send("move", when, |native| {
                native.mouse(Mouse::Moved, at, Button::Left, modifiers, 0)
            }),
        }
    }

    async fn go_to(&mut self, at: (f32, f32)) -> Result<()> {
        if self.trail.last() != Some(&at) {
            self.point_at(at, Instant::now())?;
            self.pass(2).await?;
        }
        Ok(())
    }

    async fn button(&mut self, down: bool, button: Button, clicks: u8) -> Result<()> {
        let (at, modifiers) = (self.pointer(), self.shift_state);
        let (name, what) = match down {
            true => ("press", Mouse::Down),
            false => ("release", Mouse::Up),
        };
        self.held = down.then_some((button, modifiers));
        self.last_move = None;
        self.send(name, Instant::now(), |native| {
            native.mouse(what, at, button, modifiers, clicks)
        })
    }

    fn inside(&self, at: (f32, f32)) -> Result<()> {
        let (width, height) = self.native.size();
        ensure!(
            (0.0..width).contains(&at.0) && (0.0..height).contains(&at.1),
            "{} {} is outside the window, which is {width} by {height} points",
            at.0,
            at.1
        );
        Ok(())
    }

    async fn obey(&mut self, command: Command) -> Result<Value> {
        self.freeze = Duration::ZERO;
        let hands = matches!(
            command,
            Command::Click { .. } | Command::Press { .. } | Command::Drag { .. }
        );
        ensure!(
            !hands || self.held.is_none(),
            "a mouse button is still down; say release first"
        );
        match command {
            Command::Move { to } => {
                if self.held.is_none() {
                    self.inside(to)?;
                }
                self.point_at(to, Instant::now())?;
                self.told().await
            }
            Command::Click {
                at,
                button,
                modifiers,
                count,
            } => {
                self.inside(at)?;
                self.set_modifiers(modifiers).await?;
                self.go_to(at).await?;
                for click in 1..=count {
                    if click > 1 {
                        self.pass(BETWEEN_CLICKS).await?;
                    }
                    self.button(true, button, click).await?;
                    self.pass(HOLD).await?;
                    self.button(false, button, click).await?;
                }
                let answer = self.told().await;
                self.set_modifiers(Modifiers::NONE).await?;
                answer
            }
            Command::Press {
                at,
                button,
                modifiers,
            } => {
                let at = at.unwrap_or(self.pointer());
                self.inside(at)?;
                self.set_modifiers(modifiers).await?;
                self.go_to(at).await?;
                self.button(true, button, 1).await?;
                self.told().await
            }
            Command::Release { at } => {
                let Some((button, _)) = self.held else {
                    bail!("no mouse button is down");
                };
                if let Some(at) = at {
                    self.go_to(at).await?;
                }
                self.button(false, button, 1).await?;
                let answer = self.told().await;
                self.set_modifiers(Modifiers::NONE).await?;
                answer
            }
            Command::Drag {
                from,
                to,
                steps,
                button,
                modifiers,
            } => {
                self.inside(from)?;
                self.set_modifiers(modifiers).await?;
                self.go_to(from).await?;
                self.button(true, button, 1).await?;
                self.pass(HOLD).await?;
                let far = (to.0 - from.0).hypot(to.1 - from.1);
                let steps = steps.unwrap_or(((far / 12.0) as u32).clamp(8, 60));
                let merged = self
                    .every_refresh(steps, |driver, step, when| {
                        let part = step as f32 / steps as f32;
                        let at = (
                            from.0 + (to.0 - from.0) * part,
                            from.1 + (to.1 - from.1) * part,
                        );
                        driver.point_at(at, when)
                    })
                    .await?;
                self.pass(HOLD).await?;
                self.button(false, button, 1).await?;
                let mut answer = self.told().await?;
                if merged > 0 {
                    answer["merged_moves"] = json!(merged);
                }
                self.set_modifiers(Modifiers::NONE).await?;
                Ok(answer)
            }
            Command::Scroll { at, by, modifiers } => {
                self.inside(at)?;
                self.set_modifiers(modifiers).await?;
                self.go_to(at).await?;
                let far = by.0.abs().max(by.1.abs());
                let steps = ((far / 14.0).ceil() as u32).clamp(2, 60);
                let mut sent = (0, 0);
                let merged = self
                    .every_refresh(steps, |driver, step, when| {
                        let part = step as f32 / steps as f32;
                        let reached = ((by.0 * part).round() as i32, (by.1 * part).round() as i32);
                        let now = (reached.0 - sent.0, reached.1 - sent.1);
                        sent = reached;
                        let phase = if step == 1 {
                            Phase::Began
                        } else {
                            Phase::Changed
                        };
                        driver.send("scroll", when, |native| {
                            native.scroll(at, now, phase, modifiers)
                        })
                    })
                    .await?;
                self.native.scroll(at, (0, 0), Phase::Ended, modifiers)?;
                let mut answer = self.told().await?;
                if merged > 0 {
                    answer["merged_moves"] = json!(merged);
                }
                self.set_modifiers(Modifiers::NONE).await?;
                Ok(answer)
            }
            Command::Wheel {
                at,
                notches,
                modifiers,
            } => {
                self.inside(at)?;
                self.set_modifiers(modifiers).await?;
                self.go_to(at).await?;
                let count = (notches.abs().ceil() as u32).clamp(1, 60);
                for _ in 0..count {
                    self.send("wheel", Instant::now(), |native| {
                        native.wheel(at, notches.signum() as i32, modifiers)
                    })?;
                    self.pass(4).await?;
                }
                let answer = self.told().await;
                self.set_modifiers(Modifiers::NONE).await?;
                answer
            }
            Command::Zoom { at, by } => {
                self.inside(at)?;
                self.go_to(at).await?;
                let steps = ((by.abs() * 40.0).ceil() as u32).clamp(4, 60);
                self.every_refresh(steps, |driver, step, when| {
                    let phase = if step == 1 {
                        Phase::Began
                    } else {
                        Phase::Changed
                    };
                    driver.send("pinch", when, |native| {
                        native.magnify(at, f64::from(by) / f64::from(steps), phase)
                    })
                })
                .await?;
                self.native.magnify(at, 0.0, Phase::Ended)?;
                self.told().await
            }
            Command::Keys(chords) => {
                let keys = chords
                    .iter()
                    .map(|chord| self.native.chord(&chord.key, chord.modifiers))
                    .collect::<Result<Vec<_>>>()?;
                self.press_keys(&keys).await
            }
            Command::Type(text) => {
                let keys = text
                    .chars()
                    .map(|character| match character {
                        '\n' => self.native.chord("enter", Modifiers::NONE),
                        '\t' => self.native.chord("tab", Modifiers::NONE),
                        _ => self
                            .native
                            .chord(character.encode_utf8(&mut [0; 4]), Modifiers::NONE),
                    })
                    .collect::<Result<Vec<_>>>()?;
                self.press_keys(&keys).await
            }
            Command::Wait { seconds } => self.wait(Duration::from_secs_f32(seconds)).await,
            Command::Shot { name, part, small } => self.shot(&name, part, small).await,
            Command::Look { find } => self.look(find.as_deref()).await,
            Command::Resize { width, height } => {
                let at = Instant::now();
                self.send("resize", at, |native| {
                    native.resize(width, height);
                    Ok(())
                })?;
                let mut answer = self.told().await?;
                let (width, height) = self.native.size();
                answer["window"] = json!({"width": width, "height": height});
                Ok(answer)
            }
            Command::Dialog(path) => {
                let was_open = dialogs::waiting().is_some();
                dialogs::answer(path.as_deref())?;
                if was_open {
                    self.pass(2).await?;
                    return Ok(json!({}));
                }
                Ok(json!({"kept_for": "the next file dialog"}))
            }
            Command::Menu(path) => self.menu(&path).await,
            Command::Help => Ok(json!({"commands": command::HELP})),
            Command::Quit => Ok(json!({"quitting": true})),
        }
    }

    /// Sends one input per refresh, as a 120 Hz trackpad does. Inputs that
    /// came due while the app was busy are merged, as macOS merges them.
    /// Returns how many were.
    async fn every_refresh(
        &mut self,
        steps: u32,
        mut input: impl FnMut(&mut Self, u32, Instant) -> Result<()>,
    ) -> Result<u32> {
        let first = self.next_moment();
        let place = |step: u32| {
            let phase = PHASES[step as usize % PHASES.len()] - PHASES[1];
            first + PERIOD.mul_f64((f64::from(step - 1) + phase).max(0.0))
        };
        let (mut step, mut merged) = (1, 0);
        while step <= steps {
            self.reach(place(step)).await?;
            let now = Instant::now();
            while step < steps && place(step + 1) <= now {
                step += 1;
                merged += 1;
            }
            input(self, step, place(step))?;
            step += 1;
        }
        Ok(merged)
    }

    async fn press_keys(&mut self, keys: &[(u16, Modifiers)]) -> Result<Value> {
        for (index, (code, modifiers)) in keys.iter().enumerate() {
            if index > 0 {
                self.pass(BETWEEN_KEYS).await?;
            }
            self.set_modifiers(*modifiers).await?;
            self.send("key", Instant::now(), |native| {
                native.key(*code, *modifiers, true)
            })?;
            self.pass(KEY_DOWN).await?;
            self.native.key(*code, *modifiers, false)?;
        }
        let answer = self.told().await;
        self.set_modifiers(Modifiers::NONE).await?;
        answer
    }

    /// Waits for the results and puts them into words.
    async fn told(&mut self) -> Result<Value> {
        let shown = self.results().await?;
        Ok(report(&shown))
    }

    async fn menu(&mut self, path: &[String]) -> Result<Value> {
        let entries = self.native.menus();
        let Some(name) = path.last() else {
            let lines: Vec<Value> = entries
                .iter()
                .map(|entry| {
                    let mut line = json!({"item": format!("{} > {}", entry.menu, entry.name)});
                    if let Some(shortcut) = &entry.shortcut {
                        line["shortcut"] = json!(shortcut);
                    }
                    if !entry.enabled {
                        line["enabled"] = json!(false);
                    }
                    line
                })
                .collect();
            return Ok(json!({"menu": lines}));
        };
        let plain = |text: &str| text.trim_end_matches(['…', '.']).trim().to_lowercase();
        let mut found = entries.iter().filter(|entry| {
            plain(&entry.name) == plain(name)
                && (path.len() < 2 || plain(&entry.menu) == plain(&path[0]))
        });
        let entry = found.next().with_context(|| {
            format!(
                "the menu bar has no {}; say menu to see all of it",
                path.join(" > ")
            )
        })?;
        ensure!(entry.enabled, "{} > {} is grey", entry.menu, entry.name);
        self.send("menu", Instant::now(), |native| {
            native.choose(entry);
            Ok(())
        })?;
        self.told().await
    }

    /// What the app has not finished, in a person's words. A picture that is
    /// still being refined counts, an endless one does not.
    fn unfinished(&mut self) -> Result<Vec<&'static str>> {
        let gave_up_on = self.gave_up_on;
        self.studio(|s| {
            let mut busy = Vec::new();
            if !s.cad_idle() {
                busy.push("the solid is being computed");
            }
            if s.update_busy() {
                busy.push("a file, picture or shader is being read or written");
            }
            // A view that takes no more pictures reports an error instead.
            if s.render_error.is_none() {
                let behind = s.frame_generation != s.generation || s.samples == 0;
                if behind && gave_up_on != Some(s.generation) {
                    busy.push("the 3D view is being drawn");
                } else if s.pacing.is_moving() || s.pacing.reduced() {
                    busy.push("the 3D view is coming to rest");
                } else if s.settings.mode.progressive()
                    && s.samples < s.requested_samples(s.settings.max_samples)
                {
                    busy.push("the 3D view is being refined");
                }
            }
            busy
        })
    }

    async fn wait(&mut self, limit: Duration) -> Result<Value> {
        let began = Instant::now();
        self.gave_up_on = None;
        // A result from another thread or process needs a turn to arrive, and
        // an animation may start with it.
        const QUIET: u32 = 8;
        let mut quiet = 0;
        let mut left = Vec::new();
        self.pass(2).await?;
        while quiet < QUIET && dialogs::waiting().is_none() {
            left = self.unfinished()?;
            quiet = if left.is_empty() { quiet + 1 } else { 0 };
            let moving = left.is_empty() && self.watch.still_for < QUIET;
            if moving {
                left.push("something in the window is moving");
                quiet = quiet.min(QUIET - 1);
            }
            if began.elapsed() >= limit {
                break;
            }
            self.next().await?;
        }
        let done = quiet >= QUIET;
        let mut answer = json!({
            "done": done,
            "waited_ms": tenths(began.elapsed().as_secs_f64() * 1000.0),
            "mac_load": load_average(),
        });
        if !done && dialogs::waiting().is_none() {
            answer["not_done"] = json!(left);
        }
        if let Some(changed) = self.watch.changed_at.and_then(|number| {
            driven::frames_after(number - 1)
                .first()
                .and_then(|frame| frame.finished)
        }) && changed > self.last_input
        {
            let shown = self.at(refresh_after(changed, self.start));
            answer["ms"] = json!(tenths(
                shown
                    .saturating_duration_since(self.last_input)
                    .as_secs_f64()
                    * 1000.0
            ));
        }
        Ok(answer)
    }

    async fn shot(&mut self, name: &str, part: Option<[f32; 4]>, small: bool) -> Result<Value> {
        self.pass(2).await?;
        let scale = self.scale()?;
        let pixels = driven::pixels().context("the window has not drawn anything yet")?;
        let path = self.folder.join(format!("{name}.png"));
        let target = path.clone();
        let (width, height) = self
            .cx
            .background_executor()
            .spawn(async move { write_picture(pixels, scale, part, small, &target) })
            .await?;
        Ok(json!({
            "picture": path.display().to_string(),
            "pixels": [width, height],
            "pixels_per_point": if small { 1.0 } else { scale },
        }))
    }

    async fn look(&mut self, find: Option<&str>) -> Result<Value> {
        // A person who rests the pointer sees the tooltip.
        if let Some(moved) = self.last_move
            && self.held.is_none()
        {
            while moved.elapsed() < TOOLTIP {
                self.next().await?;
            }
        }
        self.pass(2).await?;
        let scale = self.scale()?;
        let colors = self.studio(|s| s.theme.colors())?;
        let palette = look::Palette {
            chosen: [
                rgb(colors.accent).into(),
                rgb(colors.accent_soft).into(),
                rgb(colors.accent_hover).into(),
                rgb(colors.accent_text).into(),
            ],
        };
        let painted = driven::painted().context("the window has not drawn anything yet")?;
        let reading = look::read(&painted, scale, &self.trail, &palette);
        let mut answer = reading.json(find);
        answer["cursor"] = json!(self.native.cursor());
        Ok(answer)
    }

    /// What every answer says when there is something to say.
    fn surroundings(&mut self) -> Result<Value> {
        let mut fields = json!({});
        let busy = self.unfinished()?;
        if !busy.is_empty() {
            fields["busy"] = json!(busy);
        }
        let answered = dialogs::answered();
        if !answered.is_empty() {
            fields["dialogs_answered"] = json!(answered);
        }
        if let Some(dialog) = dialogs::waiting() {
            fields["dialog_open"] = dialog;
        }
        if let Some(question) = alert::open() {
            fields["alert_open"] = question;
        }
        let freeze = std::mem::take(&mut self.freeze);
        if freeze > PERIOD * 3 {
            fields["frozen_ms"] = json!(tenths(freeze.as_secs_f64() * 1000.0));
        }
        Ok(fields)
    }
}

/// The times of a command's inputs: the slowest one, and each kind by itself
/// when there are several.
fn report(shown: &[Shown]) -> Value {
    let mut answer = json!({"ms": null, "late": false});
    let slowest = shown
        .iter()
        .filter_map(|shown| shown.result)
        .max_by(|a, b| a.ms.total_cmp(&b.ms));
    if let Some(slowest) = slowest {
        answer["ms"] = json!(tenths(slowest.ms));
        if slowest.ms - slowest.first_ms > 0.1 {
            answer["first_change_ms"] = json!(tenths(slowest.first_ms));
        }
    } else if !shown.is_empty() {
        answer["result"] = json!("nothing changed in the window");
    }
    let late = shown
        .iter()
        .filter_map(|shown| shown.result)
        .map(|seen| seen.late_by)
        .max()
        .unwrap_or(0);
    if late > 0 {
        answer["late"] = json!(true);
        answer["late_by_frames"] = json!(late);
    }
    if shown.iter().any(|shown| shown.gave_up) {
        answer["late"] = json!(true);
        answer["result"] = json!(format!(
            "the 3D view did not show it within {} ms",
            GIVE_UP.as_millis()
        ));
    }
    if shown.len() < 2 {
        return answer;
    }
    let mut kinds: Vec<&'static str> = Vec::new();
    for shown in shown {
        if !kinds.contains(&shown.name) {
            kinds.push(shown.name);
        }
    }
    let mut inputs = json!({});
    for kind in kinds {
        let of_kind: Vec<_> = shown.iter().filter(|shown| shown.name == kind).collect();
        let mut times: Vec<f64> = of_kind
            .iter()
            .filter_map(|shown| Some(shown.result?.ms))
            .collect();
        times.sort_by(f64::total_cmp);
        inputs[kind] = match (of_kind.len(), times.as_slice()) {
            (1, []) => Value::Null,
            (1, [ms, ..]) => json!(tenths(*ms)),
            (count, times) => json!({
                "count": count,
                "changed_nothing": count - times.len(),
                "median_ms": times.get(times.len() / 2).map(|ms| tenths(*ms)),
                "worst_ms": times.last().map(|ms| tenths(*ms)),
                "late": of_kind
                    .iter()
                    .filter(|shown| shown.gave_up || shown.result.is_some_and(|r| r.late_by > 0))
                    .count(),
            }),
        };
    }
    answer["inputs"] = inputs;
    answer
}

/// Writes a frame, or a part of it, as a PNG and returns its size.
fn write_picture(
    pixels: driven::Pixels,
    scale: f32,
    part: Option<[f32; 4]>,
    small: bool,
    path: &Path,
) -> Result<(u32, u32)> {
    let driven::Pixels {
        width,
        height,
        mut bgra,
    } = pixels;
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
        // The window is opaque, whatever was blended into it.
        pixel[3] = 255;
    }
    let picture = image::RgbaImage::from_raw(width as u32, height as u32, bgra)
        .context("the frame has another size than it says")?;
    let mut picture = image::DynamicImage::ImageRgba8(picture);
    if let Some(part) = part {
        let [x, y, w, h] = part.map(|value| (value.max(0.0) * scale).round() as u32);
        ensure!(
            x < picture.width() && y < picture.height() && w > 0 && h > 0,
            "that part is outside the window"
        );
        picture = picture.crop_imm(x, y, w, h);
    }
    if small && scale > 1.0 {
        let points = |value: u32| ((value as f32 / scale).round() as u32).max(1);
        picture = picture.resize_exact(
            points(picture.width()),
            points(picture.height()),
            image::imageops::FilterType::Triangle,
        );
    }
    let picture = picture.into_rgb8();
    picture
        .save(path)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(picture.dimensions())
}

#[cfg(test)]
mod tests {
    use super::*;
    use watch::Seen;

    fn arguments(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn a_driven_run_takes_its_own_options_and_leaves_the_others() {
        let mut words = arguments("--open part.supersolid --light --drive out --size 1200x700");
        let options = DriveOptions::take(&mut words).unwrap().unwrap();
        assert_eq!(
            options,
            DriveOptions {
                folder: "out".into(),
                size: (1200.0, 700.0),
                light: true,
            }
        );
        assert_eq!(words, ["--open", "part.supersolid"]);

        let mut words = arguments("--size 1200x700");
        assert_eq!(DriveOptions::take(&mut words).unwrap(), None);
        assert_eq!(words.len(), 2);
        assert!(DriveOptions::take(&mut arguments("--drive")).is_err());
        assert!(DriveOptions::take(&mut arguments("--drive --light")).is_err());
        assert!(DriveOptions::take(&mut arguments("--drive out --size 10x10")).is_err());
    }

    #[test]
    fn the_answer_tells_the_slowest_input_and_counts_the_late_ones() {
        let shown = |name, ms, late_by| Shown {
            name,
            result: Some(Seen {
                ms,
                late_by,
                first_ms: ms,
            }),
            gave_up: false,
        };
        let nothing = Shown {
            name: "press",
            result: None,
            gave_up: false,
        };
        let answer = report(&[shown("move", 9.26, 0)]);
        assert_eq!(answer, json!({"ms": 9.3, "late": false}));

        let answer = report(&[
            nothing,
            shown("move", 12.0, 0),
            shown("move", 30.0, 2),
            shown("move", 14.0, 0),
            shown("release", 10.0, 0),
        ]);
        assert_eq!(answer["ms"], json!(30.0));
        assert_eq!(answer["late"], json!(true));
        assert_eq!(answer["late_by_frames"], json!(2));
        assert_eq!(answer["inputs"]["press"], Value::Null);
        assert_eq!(answer["inputs"]["move"]["median_ms"], json!(14.0));
        assert_eq!(answer["inputs"]["move"]["late"], json!(1));

        let answer = report(&[nothing]);
        assert_eq!(answer["ms"], Value::Null);
        assert_eq!(answer["late"], json!(false));
        assert!(answer["result"].as_str().unwrap().contains("nothing"));
    }

    #[test]
    fn pictures_keep_colors_and_can_be_a_part_of_the_window() {
        let path = std::env::temp_dir().join(format!("drive-picture-{}.png", std::process::id()));
        let mut bgra = vec![0; 8 * 4 * 4];
        for (index, pixel) in bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            pixel.copy_from_slice(&[if index % 8 < 4 { 200 } else { 0 }, 20, 90, 0]);
        }
        let pixels = |bgra: &[u8]| driven::Pixels {
            width: 8,
            height: 4,
            bgra: bgra.to_vec(),
        };
        assert_eq!(
            write_picture(pixels(&bgra), 2.0, None, false, &path).unwrap(),
            (8, 4)
        );
        let read = image::open(&path).unwrap().into_rgb8();
        assert_eq!(read.get_pixel(0, 0).0, [90, 20, 200]);
        assert_eq!(read.get_pixel(7, 3).0, [90, 20, 0]);
        assert_eq!(
            write_picture(pixels(&bgra), 2.0, Some([2.0, 0.0, 2.0, 1.0]), true, &path).unwrap(),
            (2, 1)
        );
        assert!(
            write_picture(pixels(&bgra), 2.0, Some([9.0, 0.0, 2.0, 1.0]), false, &path).is_err()
        );
        let _ = std::fs::remove_file(path);
    }
}
