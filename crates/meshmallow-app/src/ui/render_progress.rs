//! Rendered viewport progress: a slim bar at the bottom of the viewport with
//! the sample count, the time spent and left, and Pause and Stop, plus the
//! same numbers for the Render page's Sampling header.
//!
//! Pausing asks the worker for no more samples than the film already holds;
//! the renderer keeps the film when only the sample target changes, so
//! resuming continues where it stopped. Any change that starts a new film
//! (an edit, a camera move) clears a pause.
use super::assets::{Icon, icon};
use super::components::*;
use super::tokens::*;
use crate::app::Studio;
use crate::platform::Instant;
use crate::theme::Colors;
use gpui::{prelude::*, *};

/// Whether the viewport keeps sampling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Hold {
    #[default]
    Running,
    /// Sampling waits at the current count; Resume continues the film.
    Paused,
    /// Sampling ended early; the bar folds to a one-line summary.
    Stopped,
}

/// Timing of the film the Rendered viewport is accumulating.
#[derive(Clone, Debug, Default)]
pub(crate) struct RenderProgress {
    pub hold: Hold,
    /// The generation the timings below belong to.
    generation: u64,
    /// When this film's first sample arrived.
    started: Option<Instant>,
    /// When its latest sample arrived, and how many it had then.
    latest: Option<(Instant, u32)>,
    /// Time spent while paused, excluded from the rate.
    paused_at: Option<Instant>,
    idle: f32,
}

impl RenderProgress {
    /// A new film begins: forget the old timings and any pause.
    pub(crate) fn restart(&mut self) {
        *self = Self::default();
    }

    fn observe(&mut self, generation: u64, samples: u32) {
        if generation != self.generation || samples == 0 {
            let hold = if generation == self.generation {
                self.hold
            } else {
                Hold::Running
            };
            *self = Self {
                hold,
                generation,
                ..Self::default()
            };
            if samples == 0 {
                return;
            }
        }
        let now = Instant::now();
        self.started.get_or_insert(now);
        if self.latest.is_none_or(|(_, seen)| seen != samples) {
            self.latest = Some((now, samples));
        }
    }

    /// Seconds spent sampling so far.
    fn elapsed(&self) -> f32 {
        match (self.started, self.latest) {
            (Some(started), Some((latest, _))) => {
                (latest.duration_since(started).as_secs_f32() - self.idle).max(0.)
            }
            _ => 0.,
        }
    }

    /// Seconds left at the current rate to reach `target` samples.
    fn remaining(&self, samples: u32, target: u32) -> Option<f32> {
        let elapsed = self.elapsed();
        (samples > 1 && elapsed > 0.05 && target > samples)
            .then(|| elapsed / samples as f32 * (target - samples) as f32)
    }
}

/// "0:04", "1:23", "1:02:05".
pub(crate) fn clock(seconds: f32) -> String {
    let total = seconds.max(0.).round() as u64;
    let (hours, minutes, secs) = (total / 3600, total / 60 % 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    }
}

/// The film's state in words, for the bar and the Sampling header.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Progress {
    pub samples: u32,
    pub target: u32,
    pub fraction: f32,
    pub elapsed: String,
    /// Time left at the current rate, while sampling.
    pub left: Option<String>,
    pub done: bool,
    pub hold: Hold,
}

impl Studio {
    /// Record the latest frame's sample count against the film's clock.
    pub(crate) fn observe_render_progress(&mut self) {
        let generation = self.generation;
        let samples = self.samples;
        self.render_progress.observe(generation, samples);
    }

    /// Progress of the Rendered viewport, or `None` in other modes.
    pub(crate) fn render_progress(&self) -> Option<Progress> {
        if !self.settings.mode.progressive() {
            return None;
        }
        let target = self.scene.render.max_samples.max(1);
        let samples = self.samples.min(target);
        let converged = self.frame.as_ref().is_some_and(|frame| frame.converged);
        let hold = self.render_progress.hold;
        let done = samples >= target || converged;
        Some(Progress {
            samples,
            target,
            fraction: (samples as f32 / target as f32).clamp(0., 1.),
            elapsed: clock(self.render_progress.elapsed()),
            left: (!done && hold == Hold::Running)
                .then(|| self.render_progress.remaining(samples, target))
                .flatten()
                .map(clock),
            done,
            hold,
        })
    }

    /// The sample target the worker is asked for: the film's own count
    /// while paused or stopped, so it holds without losing the film.
    pub(crate) fn requested_samples(&self, max: u32) -> u32 {
        match self.render_progress.hold {
            Hold::Running => max,
            Hold::Paused | Hold::Stopped => self.samples.clamp(1, max.max(1)),
        }
    }

    pub(crate) fn set_render_hold(&mut self, hold: Hold, cx: &mut Context<Self>) {
        let progress = &mut self.render_progress;
        if progress.hold == hold {
            return;
        }
        let now = Instant::now();
        match hold {
            Hold::Running => {
                if let Some(paused) = progress.paused_at.take() {
                    progress.idle += now.duration_since(paused).as_secs_f32();
                }
            }
            _ => {
                progress.paused_at.get_or_insert(now);
            }
        }
        progress.hold = hold;
        self.status = match hold {
            Hold::Running => "Rendering resumed".into(),
            Hold::Paused => format!(
                "Paused at {}",
                super::format::plural(self.samples as usize, "sample", "samples")
            ),
            Hold::Stopped => format!(
                "Stopped at {}",
                super::format::plural(self.samples as usize, "sample", "samples")
            ),
        };
        self.request_more_samples();
        cx.notify();
    }
}

fn bar(t: Colors, fraction: f32, paused: bool) -> Div {
    div()
        .w(px(120.))
        .h(px(4.))
        .flex_shrink_0()
        .rounded_full()
        .bg(rgb(t.control_active))
        .child(
            div()
                .h_full()
                .rounded_full()
                .w(relative(fraction))
                .bg(rgb(if paused { t.text_muted } else { t.accent })),
        )
}

fn hold_button(
    t: Colors,
    id: &'static str,
    glyph: Icon,
    label: &'static str,
    detail: &'static str,
    hold: Hold,
    cx: &mut Context<Studio>,
) -> Stateful<Div> {
    row()
        .id(id)
        .h(px(H_SM))
        .px(px(SP_2))
        .gap(px(SP_1))
        .rounded(px(R_SM))
        .cursor_pointer()
        .text_size(px(TEXT_SM))
        .font_weight(WEIGHT_MEDIUM)
        .text_color(rgb(t.text))
        .hover(move |d| d.bg(rgb(t.control_hover)))
        .child(icon(glyph, 11., t.text_muted))
        .child(label)
        .tooltip(tip(t, detail, None))
        .on_click(cx.listener(move |s, _, _, cx| {
            cx.stop_propagation();
            s.set_render_hold(hold, cx);
        }))
}

/// The bar at the bottom of the Rendered viewport. While sampling it shows
/// the progress, the count, the time spent and left, and Pause and Stop;
/// once done or stopped it folds to one quiet line.
pub(crate) fn strip(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Option<Stateful<Div>> {
    let progress = s.render_progress()?;
    let denoise = super::inspector::denoise_brief(s);
    let counts = format!(
        "{} / {} samples",
        super::format::count(progress.samples as usize),
        super::format::count(progress.target as usize)
    );
    let state = match (progress.done, progress.hold) {
        (true, _) => "Rendered",
        (_, Hold::Paused) => "Paused",
        (_, Hold::Stopped) => "Stopped",
        _ => "Rendering",
    };
    let times = match &progress.left {
        Some(left) => format!("{} · {} left", progress.elapsed, left),
        None => progress.elapsed.clone(),
    };
    let running = !progress.done && progress.hold == Hold::Running;
    let paused = !progress.done && progress.hold == Hold::Paused;
    Some(
        hud(t)
            .id("render-progress")
            .h(px(H_MD + 6.))
            .px(px(SP_2))
            .gap(px(SP_2))
            .child(dot(
                if running {
                    t.accent
                } else if progress.done {
                    t.success
                } else {
                    t.text_muted
                },
                7.,
            ))
            .child(
                div()
                    .text_size(px(TEXT_SM))
                    .font_weight(WEIGHT_SEMIBOLD)
                    .text_color(rgb(t.text))
                    .child(state),
            )
            .when(!progress.done, |d| d.child(bar(t, progress.fraction, !running)))
            .child(
                div()
                    .tabular()
                    .text_size(px(TEXT_SM))
                    .text_color(rgb(t.text))
                    .child(counts),
            )
            .child(
                div()
                    .tabular()
                    .text_size(px(TEXT_SM))
                    .text_color(rgb(t.text_muted))
                    .child(times),
            )
            .when_some(denoise, |d, denoise| {
                d.child(
                    row()
                        .gap(px(SP_1))
                        .text_size(px(TEXT_SM))
                        .text_color(rgb(t.text_muted))
                        .child(icon(Icon::Denoise, 12., t.text_faint))
                        .child(denoise),
                )
            })
            .when(!progress.done, |d| {
                d.child(vrule(t, 16.))
                    .child(if paused || progress.hold == Hold::Stopped {
                        hold_button(
                            t,
                            "render-resume",
                            Icon::Play,
                            "Resume",
                            "Keep sampling this frame",
                            Hold::Running,
                            cx,
                        )
                    } else {
                        hold_button(
                            t,
                            "render-pause",
                            Icon::Pause,
                            "Pause",
                            "Hold the samples so far; Resume continues the same frame",
                            Hold::Paused,
                            cx,
                        )
                    })
                    .when(progress.hold != Hold::Stopped, |d| {
                        d.child(hold_button(
                            t,
                            "render-stop",
                            Icon::Stop,
                            "Stop",
                            "Finish at the samples so far",
                            Hold::Stopped,
                            cx,
                        ))
                    })
            })
            .tooltip(tip_detail(
                t,
                "Rendered viewport",
                "Samples refine the image until the target or the noise threshold is reached. Any change starts a new frame.",
                None,
            )),
    )
}

/// The Sampling header's summary: "129 / 1024 · 0:28 left".
pub(crate) fn sampling_detail(s: &Studio) -> Option<String> {
    let progress = s.render_progress()?;
    Some(match (&progress.left, progress.done, progress.hold) {
        (_, true, _) => format!("{} samples · {}", progress.samples, progress.elapsed),
        (_, false, Hold::Paused) => format!("{} / {} · paused", progress.samples, progress.target),
        (_, false, Hold::Stopped) => {
            format!("{} / {} · stopped", progress.samples, progress.target)
        }
        (Some(left), false, Hold::Running) => {
            format!("{} / {} · {left} left", progress.samples, progress.target)
        }
        (None, false, Hold::Running) => format!("{} / {}", progress.samples, progress.target),
    })
}

#[cfg(test)]
mod tests {
    use super::{Hold, RenderProgress, clock};

    #[test]
    fn clocks_read_as_minutes_and_seconds() {
        assert_eq!(clock(4.2), "0:04");
        assert_eq!(clock(83.), "1:23");
        assert_eq!(clock(3725.), "1:02:05");
    }

    #[test]
    fn a_new_film_clears_the_clock_and_any_pause() {
        let mut progress = RenderProgress::default();
        progress.observe(3, 1);
        progress.hold = Hold::Paused;
        progress.observe(3, 2);
        assert_eq!(progress.hold, Hold::Paused);
        progress.observe(4, 1);
        assert_eq!(progress.hold, Hold::Running);
        assert!(progress.remaining(1, 10).is_none());
    }
}
