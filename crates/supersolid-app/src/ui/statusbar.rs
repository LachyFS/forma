//! Status bar: contextual input hints on the left, the latest status message,
//! then selection, render progress and update state on the right. Developer
//! telemetry (frame and regeneration times, the GPU) folds into one quiet
//! performance readout whose tooltip has the breakdown.
use super::STATUSBAR_HEIGHT;
use super::assets::{Icon, icon};
use super::components::*;
use super::tokens::*;
use crate::app::{Command, EditMode, Studio};
use crate::platform_shortcut;
use crate::theme::Colors;
use gpui::{prelude::*, *};
use supersolid_render::RenderMode;

/// Input hints for what the pointer and keyboard do right now.
pub(crate) fn input_hints(s: &Studio) -> Vec<(&'static str, &'static str)> {
    if let Some(hints) = s.draw_input_hints() {
        return hints;
    }
    if let Some(hints) = s.cad_tool_hints() {
        return hints;
    }
    if let Some(hints) = s.model_hints() {
        return hints;
    }
    if let Some(hints) = s.sculpt_hints() {
        return hints;
    }
    if let Some(drag) = &s.transform_drag {
        if drag.mesh_tool.is_some() {
            return vec![
                ("Return", "Apply"),
                ("Esc", "Cancel"),
                ("0–9", "Exact value"),
                (platform_shortcut("⌘", "Ctrl"), "Snap"),
            ];
        }
        return vec![
            ("Return", "Apply"),
            ("Esc", "Cancel"),
            ("X Y Z", "Axis"),
            ("⇧ Z", "Plane"),
            (platform_shortcut("⌘", "Ctrl"), "Snap"),
            ("⇧", "Precision"),
        ];
    }
    if s.box_select.is_some() {
        return vec![
            ("Drag", "Box select"),
            ("⇧", "Add"),
            (platform_shortcut("⌘", "Ctrl"), "Subtract"),
            ("Esc", "Cancel"),
        ];
    }
    if s.active_field.is_some() {
        return vec![
            ("Return", "Apply"),
            ("Esc", "Cancel"),
            ("Tab", "Next field"),
            ("⇧ Tab", "Previous"),
        ];
    }
    if let Some(hints) = s.timeline_input_hints() {
        return hints;
    }
    // An empty scene has nothing to select or transform: only the ways in.
    if s.scene.objects.is_empty() && s.edit_mode == EditMode::Object {
        return vec![
            ("⇧ A", "Add"),
            ("D", "Sketch"),
            (platform_shortcut("⌘ O", "Ctrl O"), "Open"),
        ];
    }
    if s.edit_mode == EditMode::Object {
        vec![
            ("Click", "Select"),
            ("⇧ Click", "Extend"),
            ("B", "Box"),
            ("G R S", "Move · Rotate · Scale"),
            ("Tab", "Edit"),
            ("Z", "Shading"),
            (platform_shortcut("⌘ K", "Ctrl K"), "Commands"),
        ]
    } else {
        vec![
            ("1 2 3", "Vertex · Edge · Face"),
            ("Click", "Select"),
            ("L", "Linked"),
            ("E", "Extrude"),
            ("I", "Inset"),
            ("G R S", "Transform"),
            ("Tab", "Object"),
        ]
    }
}

/// Hints for the dock editor holding keyboard focus, so typing in the Code
/// tab or working the node canvas never shows viewport keys.
fn editor_hints(
    s: &Studio,
    window: &Window,
    cx: &App,
) -> Option<Vec<(&'static str, &'static str)>> {
    if s.code_editor_focused(window, cx) {
        return Some(vec![
            (platform_shortcut("⌘ Return", "Ctrl Enter"), "Apply"),
            (platform_shortcut("⌘ Z", "Ctrl Z"), "Undo"),
            ("Tab", "Indent"),
            ("Esc", "Back to viewport"),
        ]);
    }
    if s.material_editor.nodes.focus.is_focused(window) && s.node_graph_shown() {
        return Some(crate::material_editor::nodes::status_hints(s));
    }
    None
}

impl Studio {
    /// How many objects are selected, e.g. "1 object selected".
    pub(crate) fn objects_summary(&self) -> String {
        let count = self.selected_ids().len();
        format!(
            "{} selected",
            super::format::plural(count, "object", "objects")
        )
    }

    /// The mesh component selection in the edit mode's own words, e.g.
    /// "768 faces selected". The status message and the selection readout
    /// use the same text, so the status bar shows it once.
    pub(crate) fn component_summary(&self) -> String {
        self.count_components(self.component_elements().len())
    }

    fn count_components(&self, count: usize) -> String {
        let (one, many) = match self.edit_mode {
            EditMode::Vertex => ("vertex", "vertices"),
            EditMode::Edge => ("edge", "edges"),
            _ => ("face", "faces"),
        };
        match count {
            0 => format!("No {one} selected"),
            _ => format!("{} selected", super::format::plural(count, one, many)),
        }
    }
}

/// What is selected. Object facts (face counts, features) belong to the
/// inspector, so a single mesh or part adds nothing here, and a running
/// mesh tool's values live in its floating bar, so they are not repeated.
fn selection_summary(s: &Studio) -> Option<String> {
    if let Some(summary) = s.cad_tool_summary() {
        return Some(summary);
    }
    if s.edit_mode.is_component() {
        return Some(s.count_components(s.shown_components().elements.len()));
    }
    if let Some(summary) = s.draw_summary() {
        return Some(summary);
    }
    let objects = s.selected_ids().len();
    match objects {
        0 => None,
        1 => {
            let sketch = s.scene.object_sketch(s.selected?)?;
            Some(super::format::plural(
                sketch.entities.len(),
                "curve",
                "curves",
            ))
        }
        _ => Some(s.objects_summary()),
    }
}

/// The active part's last regeneration time and its breakdown.
fn regeneration(s: &Studio) -> Option<(String, String)> {
    let (_, part) = s.timeline_part()?;
    if part.is_pending() {
        return None;
    }
    super::feature_inspector::regeneration_timing(s, part.id)
}

/// Recent frame times, so the readout shows what frames typically cost
/// rather than whichever frame came last. The first frame after a scene or
/// settings change re-uploads the scene and can take 20 times longer; one
/// such frame must not become the number the status bar shows until the
/// next edit.
#[derive(Default)]
struct FrameClock {
    /// The last frame seen, as its time and sample count: the status bar is
    /// drawn far more often than frames arrive.
    last: Option<(u64, u32)>,
    /// What the last frame was drawn from (see [`FrameChange`]).
    change: Option<FrameChange>,
    recent: std::collections::VecDeque<f64>,
}

/// What makes the next frame slow when it changes: geometry to upload, or a
/// new shading mode or film size to allocate.
#[derive(Clone, Copy, Debug, PartialEq)]
struct FrameChange {
    scene_revision: u64,
    mode: RenderMode,
    size: (u32, u32),
}

impl FrameChange {
    fn of(s: &Studio) -> Self {
        Self {
            scene_revision: s.scene_revision,
            mode: s.settings.mode,
            size: (s.settings.width, s.settings.height),
        }
    }
}

impl FrameClock {
    const WINDOW: usize = 24;

    /// Note a frame. The first frame after a change, and the very first
    /// one, are left out of the typical time: they pay for the upload, not
    /// for drawing.
    fn record(&mut self, render_ms: f64, samples: u32, change: FrameChange) {
        let key = (render_ms.to_bits(), samples);
        if render_ms <= 0. || self.last == Some(key) {
            return;
        }
        self.last = Some(key);
        let first = self.change != Some(change);
        self.change = Some(change);
        if first {
            return;
        }
        if self.recent.len() == Self::WINDOW {
            self.recent.pop_front();
        }
        self.recent.push_back(render_ms);
    }

    /// The median of recent frames; with fewer than three, the fastest, so a
    /// lone slow first frame is never the headline.
    fn typical(&self) -> Option<f64> {
        let mut times: Vec<f64> = self.recent.iter().copied().collect();
        times.sort_by(f64::total_cmp);
        match times.len() {
            0 => None,
            1 | 2 => times.first().copied(),
            n => Some(times[n / 2]),
        }
    }
}

thread_local! {
    static FRAMES: std::cell::RefCell<FrameClock> = Default::default();
}

/// The frame time to show: typical of recent frames, or none until a frame
/// after the latest scene change has been seen, so a lone upload frame is
/// never shown as the headline.
fn frame_time(s: &Studio) -> Option<f64> {
    FRAMES.with(|clock| {
        let mut clock = clock.borrow_mut();
        clock.record(s.render_ms, s.samples, FrameChange::of(s));
        clock.typical()
    })
}

/// The performance readout's tooltip: frame time, the active part's last
/// regeneration and the GPU, one fact per line.
fn performance_detail(s: &Studio, typical: Option<f64>) -> String {
    let mut lines = vec![match typical {
        Some(typical) => format!("Frame {typical:.1} ms typical · last {:.1} ms", s.render_ms),
        None => format!("Last frame {:.1} ms, measuring", s.render_ms),
    }];
    if let Some((total, detail)) = regeneration(s) {
        lines.push(format!("Part regenerated in {total} · {detail}"));
    }
    if s.settings.mode == RenderMode::Rendered {
        lines.push(format!(
            "{} of {} samples",
            s.samples, s.settings.max_samples
        ));
    }
    lines.push(s.device_name.clone());
    lines.join("\n")
}

/// Approximate drawn width of a hint pair, for whole-pair truncation.
fn hint_width(keys: &str, label: &str) -> f32 {
    let caps: f32 = keys
        .split_whitespace()
        .map(|key| 10. + key.chars().count() as f32 * 6.5)
        .sum();
    caps + label.chars().count() as f32 * 6. + 18.
}

fn segment_text(t: Colors, text: impl Into<SharedString>) -> Div {
    div()
        .flex_shrink_0()
        .whitespace_nowrap()
        .tabular()
        .text_color(rgb(t.text_muted))
        .child(text.into())
}

pub(super) fn statusbar(
    t: Colors,
    s: &Studio,
    window: &Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    use crate::updater::State;
    let wide = f32::from(window.viewport_size().width) >= 1280.;
    let typical = frame_time(s);
    let health = if s.render_error.is_some() {
        t.danger
    } else if s.frame.is_none() {
        t.warning
    } else {
        t.success
    };
    // Keep whole hint pairs that fit beside the right-hand readouts, which
    // are estimated from their text at the 11 px status size.
    let width = f32::from(window.viewport_size().width);
    let text = |chars: usize| chars as f32 * 6.2;
    let message = text(s.status.chars().count()).min(if wide { 420. } else { 260. }) + 24.;
    // A status message that repeats the selection readout is shown once.
    let summary = selection_summary(s).filter(|summary| *summary != s.status);
    let selection = summary
        .as_ref()
        .map_or(0., |summary| text(summary.len()) + 25.);
    // Render progress has one home, the bar along the viewport's bottom
    // edge, so the status bar does not repeat it.
    let performance = 64.;
    let dock = super::dock::statusbar_toggles_width(s);
    let mut budget = width - message - selection - performance - dock - 150.;
    let hints: Vec<_> = editor_hints(s, window, cx)
        .unwrap_or_else(|| input_hints(s))
        .into_iter()
        .take_while(|(keys, label)| {
            budget -= hint_width(keys, label);
            budget >= 0.
        })
        .collect();
    let update = match &s.updates.state {
        State::Ready(_) => Some(("Update ready", BadgeTone::Accent)),
        State::Downloading(_) => Some(("Downloading update…", BadgeTone::Neutral)),
        State::Available(_) => Some(("Update available", BadgeTone::Accent)),
        _ => None,
    };
    let message_width = if wide { 420. } else { 260. };
    // The dot and its gap sit inside the message's width.
    let status = fit_text(
        cx,
        typeset_minus(&s.status).into(),
        TEXT_SM,
        message_width - 12.,
    );
    row()
        .h(px(STATUSBAR_HEIGHT))
        .flex_shrink_0()
        .pl(px(SP_2))
        .pr(px(SP_1))
        .gap(px(SP_3))
        .bg(rgb(t.surface))
        .border_t_1()
        .border_color(rgb(t.hairline))
        .text_size(px(TEXT_SM))
        .text_color(rgb(t.text_muted))
        // The closed dock's editors, so opening one never costs the
        // viewport a row of its own.
        .when_some(super::dock::statusbar_toggles(t, s, cx), |d, toggles| {
            d.child(toggles).child(vrule(t, 12.))
        })
        // Hints shrink first; each pair is kept whole.
        .child(
            row()
                .flex_1()
                .min_w(px(0.))
                .gap(px(SP_3))
                .overflow_hidden()
                .children(hints.into_iter().map(|(keys, label)| hint(t, keys, label))),
        )
        .when(s.render_error.is_some(), |d| {
            d.child(badge(t, "Renderer error", BadgeTone::Danger))
        })
        .child(
            row()
                .id("status-message")
                .max_w(px(message_width))
                .min_w(px(0.))
                .gap(px(SP_1_5))
                .child(dot(health, 6.))
                .child(
                    div()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_color(rgb(if s.render_error.is_some() {
                            t.danger
                        } else {
                            t.text
                        }))
                        .child(status),
                )
                .tooltip(tip(t, s.status.clone(), None)),
        )
        .child(vrule(t, 12.))
        .when_some(summary, |d, summary| {
            d.child(segment_text(t, summary)).child(vrule(t, 12.))
        })
        // Developer telemetry, kept quiet: the frame time in faint text,
        // everything else on hover.
        .child(
            row()
                .id("performance")
                .gap(px(SP_1))
                .flex_shrink_0()
                .child(icon(Icon::Timer, 12., t.text_faint))
                .child(
                    div()
                        .whitespace_nowrap()
                        .tabular()
                        .text_color(rgb(t.text_faint))
                        .child(typical.map_or_else(String::new, |ms| format!("{ms:.1} ms"))),
                )
                .tooltip(tip_detail(
                    t,
                    "Performance",
                    performance_detail(s, typical),
                    None,
                )),
        )
        .child(match update {
            Some((label, tone)) => on_command(
                row()
                    .id("footer-updates")
                    .flex_shrink_0()
                    .cursor_pointer()
                    .child(badge(t, label, tone))
                    .tooltip(command_tip(t, Command::ToggleUpdates)),
                Command::ToggleUpdates,
                cx,
            )
            .into_any_element(),
            None => command_icon(
                t,
                "footer-updates",
                Icon::Update,
                Command::ToggleUpdates,
                s.updates.open,
                H_XS,
                cx,
            )
            .into_any_element(),
        })
        .child(command_icon(
            t,
            "footer-help",
            Icon::Keyboard,
            Command::ToggleHelp,
            s.help_open,
            H_XS,
            cx,
        ))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{FrameChange, FrameClock, input_hints};
    use crate::testing::{COMMAND, CTRL, NONE, TestStudio};
    use glam::Vec2;
    use gpui::MouseButton;
    use supersolid_core::{Primitive, Scene, Vec3};
    use supersolid_render::RenderMode;

    #[test]
    fn the_key_the_hints_name_snaps_a_move_and_its_click_applies_it() {
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Cube);
        scene.object_mut(id).unwrap().transform.translation = Vec3::ZERO;
        let mut studio = TestStudio::open(scene);
        studio.update(|s, _, _| s.select_objects([id].into(), Some(id)));
        let start = studio.at(Vec3::ZERO);
        let to = start + Vec2::new(83., 11.);
        // Ctrl snaps on every platform, as the first versions did.
        for key in [COMMAND, CTRL] {
            studio.drag(start, None, NONE);
            studio.keys("g");
            let named = crate::platform_shortcut("⌘", "Ctrl");
            let hints = studio.update(|s, _, _| input_hints(s));
            assert!(hints.contains(&(named, "Snap")), "{hints:?}");
            studio.hold(key);
            studio.drag(to, None, key);
            studio.press(to, MouseButton::Left, key);
            studio.release(to, MouseButton::Left, key);
            studio.hold(NONE);
            assert_eq!(studio.status(), "Move applied", "{key:?}");
            let place = studio.update(|s, _, _| s.scene.object(id).unwrap().transform.translation);
            assert_eq!(place, place.round(), "{key:?} did not snap");
            assert_ne!(place, Vec3::ZERO, "{key:?} did not move it");
            studio.keys("secondary-z");
        }
        // Bevel has hints of its own, and its status names the key too.
        let named = crate::platform_shortcut("⌘", "Ctrl");
        let hints = studio.update(|s, _, cx| {
            s.start_mesh_tool(crate::modelling::MeshTool::Bevel, cx);
            input_hints(s)
        });
        assert!(hints.contains(&(named, "Snap")), "{hints:?}");
        let status = studio.status();
        assert!(status.contains(&format!("{named} snap")), "{status}");
    }

    #[test]
    fn a_slow_frame_after_an_edit_does_not_become_the_readout() {
        let scene = |scene_revision| FrameChange {
            scene_revision,
            mode: RenderMode::Solid,
            size: (1200, 900),
        };
        let mut clock = FrameClock::default();
        assert_eq!(clock.typical(), None);
        // The first frame after loading the scene is slow and left out.
        clock.record(144.9, 1, scene(1));
        assert_eq!(clock.typical(), None);
        clock.record(7.2, 1, scene(1));
        assert_eq!(clock.typical(), Some(7.2));
        for ms in [6.9, 7.1, 7.4, 7.0] {
            clock.record(ms, 1, scene(1));
        }
        // An edit uploads the scene: its first frame is left out entirely.
        clock.record(151.3, 1, scene(2));
        assert_eq!(clock.recent.len(), 5);
        assert_eq!(clock.typical(), Some(7.1));
        // Redrawing the status bar without a new frame records nothing.
        clock.record(7.3, 1, scene(2));
        clock.record(7.3, 1, scene(2));
        assert_eq!(clock.recent.len(), 6);
        // A lone slow frame among steady ones never wins the median either.
        clock.record(98.0, 1, scene(2));
        assert_eq!(clock.typical(), Some(7.2));
        // Frames that really are slower move the readout within a window.
        for frame in 0..FrameClock::WINDOW {
            clock.record(30.0 + frame as f64 * 1e-3, 2, scene(2));
        }
        assert!(clock.typical().unwrap() > 29.);
    }
}
