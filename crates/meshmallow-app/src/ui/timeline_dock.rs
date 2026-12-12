//! The animation timeline (C8 in `docs/design/UX-AUDIT.md`): the record
//! toggle and transport, a frame ruler with the playhead and the playback
//! range, a dope sheet of every animated object that expands to property
//! groups and components, and a lite curve view of one channel.
//!
//! [`timeline_dock`] builds the strip and [`TimelineDockState`] holds its
//! interaction state, so the bottom dock can host it as a tab. Until then
//! `ui::render` mounts it above the status bar.
//!
//! Keys draw by interpolation: a diamond for smooth and eased keys, a square
//! for linear, a notched square for constant (stepped). A bar between two
//! keys means the value holds. The curve view beside the dope sheet shows
//! one channel's motion; drag the divider to widen it or expand it to the
//! full strip.
use super::components::{Tone, button_base, col, row, spacer, tip, tip_detail, vrule};
use super::tokens::*;
use crate::anim::{AnimCommand, KeyState, channel_label};
use crate::app::{Command, Field, Studio};
use crate::theme::Colors;
use gpui::{prelude::*, *};
use meshmallow_core::Scene;
use meshmallow_core::animation::{
    self, Animation, EasePreset, FCurve, HandleType, Interpolation, KeyOptions, Keyframe,
};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

/// Height of the strip.
pub(crate) const DOCK_HEIGHT: f32 = 248.;
const HEADER_H: f32 = 32.;
const RULER_H: f32 = 24.;
const ROW: f32 = 22.;
const NAMES_W: f32 = 220.;
/// Default width of the curve view, and the least either side keeps.
const GRAPH_W: f32 = 360.;
const GRAPH_MIN: f32 = 200.;
const TRACK_MIN: f32 = 200.;
/// Height of the curve view's frame labels.
const GRAPH_FOOT: f32 = 18.;
/// Rows that fit under the ruler.
const VISIBLE_ROWS: usize = ((DOCK_HEIGHT - HEADER_H - RULER_H) / ROW) as usize;
/// Pointer distance that still hits a key.
const KEY_HIT: f32 = 7.;
/// Horizontal inset of frames inside the track, so edge keys stay whole.
const TRACK_INSET: f32 = 12.;

/// One key, addressed by object, channel and frame (in thousandths).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct KeyRef {
    pub object: u64,
    pub path: String,
    pub frame: i64,
}

fn frame_id(frame: f32) -> i64 {
    (frame * 1000.).round() as i64
}

impl KeyRef {
    fn new(object: u64, path: &str, frame: f32) -> Self {
        Self {
            object,
            path: path.to_owned(),
            frame: frame_id(frame),
        }
    }
}

/// A row of the dope sheet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RowKind {
    Summary,
    Object(u64),
    /// A vector or color, by path stem (`transform.translation`).
    Group(u64, String),
    Channel(u64, String),
}

enum DockDrag {
    Scrub,
    Keys {
        origin: f32,
        delta: i32,
        before: Box<Scene>,
    },
    Marquee {
        start: Point<Pixels>,
        current: Point<Pixels>,
        additive: bool,
    },
    Range {
        end: bool,
        before: Box<Scene>,
    },
    /// The divider between the dope sheet and the curve view.
    Split {
        origin: f32,
        width: f32,
    },
}

/// Interaction state of the timeline strip.
#[derive(Default)]
pub(crate) struct TimelineDockState {
    /// Objects showing their property groups.
    pub expanded: BTreeSet<u64>,
    /// Property groups showing their components.
    pub groups: BTreeSet<(u64, String)>,
    pub selection: BTreeSet<KeyRef>,
    /// The channel the curve view shows.
    pub channel: Option<(u64, String)>,
    pub curves_hidden: bool,
    /// The curve view fills the strip in place of the dope sheet.
    pub curves_full: bool,
    /// Width of the curve view, once its divider was dragged.
    curves_width: Option<f32>,
    /// The interpolation popover.
    pub menu: bool,
    /// The pointer is over the strip: T, Delete and ⌘C / ⌘V act on keys.
    pub hovered: bool,
    clipboard: Vec<(u64, String, f32, Keyframe)>,
    drag: Option<DockDrag>,
    scroll: usize,
    /// Track bounds from the last paint, for hit testing.
    track: Rc<Cell<Bounds<Pixels>>>,
}

impl TimelineDockState {
    fn curves_width(&self) -> f32 {
        self.curves_width.unwrap_or(GRAPH_W)
    }

    /// Drop selected keys that no longer exist.
    pub(crate) fn forget_missing_keys(&mut self, scene: &Scene) {
        self.selection.retain(|key| {
            scene
                .animation
                .curve(key.object, &key.path)
                .is_some_and(|curve| curve.keys.iter().any(|k| frame_id(k.frame) == key.frame))
        });
    }

    /// Apply interpolation or handle types to the selected keys.
    pub(crate) fn retime_selected(&self, scene: &mut Scene, options: KeyOptions) -> usize {
        let mut changed = 0;
        for action in &mut scene.animation.actions {
            for curve in &mut action.curves {
                let mut touched = false;
                for key in &mut curve.keys {
                    if !self
                        .selection
                        .contains(&KeyRef::new(action.object, &curve.path, key.frame))
                    {
                        continue;
                    }
                    if let Some(interpolation) = options.interpolation {
                        key.interpolation = interpolation;
                    }
                    if let Some(easing) = options.easing {
                        key.easing = easing;
                    }
                    if let Some(handles) = options.handles {
                        key.set_handles(handles);
                    }
                    touched = true;
                    changed += 1;
                }
                if touched {
                    curve.recalc_handles();
                }
            }
        }
        changed
    }

    /// Show `object`'s channels, its location components and the first
    /// channel in the curve view (used by captures and after keying).
    pub(crate) fn reveal(&mut self, scene: &Scene, object: u64) {
        self.expanded.insert(object);
        if let Some(curve) = scene
            .animation
            .action(object)
            .and_then(|action| action.curves.first())
        {
            if let Some((stem, _)) = component_stem(&curve.path) {
                self.groups.insert((object, stem.to_owned()));
            }
            self.channel = Some((object, curve.path.clone()));
        }
    }

    /// Select every key of `object` at `frame`.
    pub(crate) fn select_frame(&mut self, scene: &Scene, object: u64, frame: f32) {
        self.selection = row_keys_at(
            &row_curves(scene, &RowKind::Object(object)),
            frame_id(frame),
        )
        .into_iter()
        .collect();
    }
}

/// The stem of a component path (`transform.translation` of
/// `transform.translation.x`) and the component's index.
fn component_stem(path: &str) -> Option<(&str, usize)> {
    let (stem, last) = path.rsplit_once('.')?;
    let index = match last {
        "x" | "r" => 0,
        "y" | "g" => 1,
        "z" | "b" => 2,
        "w" | "a" => 3,
        _ => return None,
    };
    Some((stem, index))
}

/// Rows in display order.
fn dock_rows(scene: &Scene, dock: &TimelineDockState) -> Vec<RowKind> {
    let animation = &scene.animation;
    let mut rows = Vec::new();
    for object in &scene.objects {
        let Some(action) = animation.action(object.id) else {
            continue;
        };
        if action.curves.iter().all(|curve| curve.keys.is_empty()) {
            continue;
        }
        if rows.is_empty() {
            rows.push(RowKind::Summary);
        }
        rows.push(RowKind::Object(object.id));
        if !dock.expanded.contains(&object.id) {
            continue;
        }
        let mut last_stem: Option<&str> = None;
        for curve in &action.curves {
            match component_stem(&curve.path) {
                Some((stem, _)) => {
                    if last_stem != Some(stem) {
                        rows.push(RowKind::Group(object.id, stem.to_owned()));
                        last_stem = Some(stem);
                    }
                    if dock.groups.contains(&(object.id, stem.to_owned())) {
                        rows.push(RowKind::Channel(object.id, curve.path.clone()));
                    }
                }
                None => {
                    last_stem = None;
                    rows.push(RowKind::Channel(object.id, curve.path.clone()));
                }
            }
        }
    }
    rows
}

/// The curves a row aggregates, with their objects.
fn row_curves<'a>(scene: &'a Scene, kind: &RowKind) -> Vec<(u64, &'a FCurve)> {
    let animation = &scene.animation;
    let of = |object: u64| {
        animation
            .action(object)
            .into_iter()
            .flat_map(move |action| action.curves.iter().map(move |curve| (object, curve)))
    };
    match kind {
        RowKind::Summary => scene
            .objects
            .iter()
            .flat_map(|object| of(object.id))
            .collect(),
        RowKind::Object(id) => of(*id).collect(),
        RowKind::Group(id, stem) => of(*id)
            .filter(|(_, curve)| component_stem(&curve.path).is_some_and(|(s, _)| s == stem))
            .collect(),
        RowKind::Channel(id, path) => animation
            .curve(*id, path)
            .map(|curve| (*id, curve))
            .into_iter()
            .collect(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Shape {
    Diamond,
    Square,
    Notched,
}

fn shape_of(interpolation: Interpolation) -> Shape {
    match interpolation {
        Interpolation::Linear => Shape::Square,
        Interpolation::Constant => Shape::Notched,
        _ => Shape::Diamond,
    }
}

/// One drawn key of a row: every key of the row's curves at that frame.
#[derive(Clone, Debug)]
struct Mark {
    frame: f32,
    selected: bool,
    shape: Shape,
    /// The value holds from here to the next mark.
    holds: bool,
}

fn row_marks(curves: &[(u64, &FCurve)], selection: &BTreeSet<KeyRef>) -> Vec<Mark> {
    struct Gather {
        frame: f32,
        selected: bool,
        shape: Option<Shape>,
    }
    let mut frames: BTreeMap<i64, Gather> = BTreeMap::new();
    for (object, curve) in curves {
        for key in &curve.keys {
            let id = frame_id(key.frame);
            let selected = selection.contains(&KeyRef::new(*object, &curve.path, key.frame));
            let shape = shape_of(key.interpolation);
            let entry = frames.entry(id).or_insert(Gather {
                frame: key.frame,
                selected: true,
                shape: Some(shape),
            });
            entry.selected &= selected;
            if entry.shape != Some(shape) {
                entry.shape = None;
            }
        }
    }
    let ids: Vec<i64> = frames.keys().copied().collect();
    let holds = |from: i64, to: i64| {
        let mut any = false;
        for (_, curve) in curves {
            let a = curve.keys.iter().find(|k| frame_id(k.frame) == from);
            let b = curve.keys.iter().find(|k| frame_id(k.frame) == to);
            if let (Some(a), Some(b)) = (a, b) {
                if (a.value - b.value).abs() > 1.0e-6 {
                    return false;
                }
                any = true;
            }
        }
        any
    };
    frames
        .into_iter()
        .enumerate()
        .map(|(index, (id, gather))| Mark {
            frame: gather.frame,
            selected: gather.selected,
            shape: gather.shape.unwrap_or(Shape::Diamond),
            holds: ids.get(index + 1).is_some_and(|next| holds(id, *next)),
        })
        .collect()
}

/// Every key of a row at `frame`.
fn row_keys_at(curves: &[(u64, &FCurve)], frame: i64) -> Vec<KeyRef> {
    curves
        .iter()
        .flat_map(|(object, curve)| {
            curve
                .keys
                .iter()
                .filter(move |key| frame_id(key.frame) == frame)
                .map(move |key| KeyRef::new(*object, &curve.path, key.frame))
        })
        .collect()
}

/// Frames shown across the track: the playback range and every key, padded.
pub(crate) fn span(animation: &Animation) -> (f32, f32) {
    let mut lo = animation.frame_start as f32;
    let mut hi = animation.frame_end as f32;
    if let Some((first, last)) = animation.key_range() {
        lo = lo.min(first);
        hi = hi.max(last);
    }
    if hi - lo < 10. {
        hi = lo + 10.;
    }
    let pad = (hi - lo) * 0.015;
    (lo - pad, hi + pad)
}

/// Playback settings and the frames the track shows, for painting.
#[derive(Clone, Copy, Debug)]
struct Timing {
    start: f32,
    end: f32,
    frame: f32,
    lo: f32,
    hi: f32,
}

impl Timing {
    fn of(animation: &Animation) -> Self {
        let (lo, hi) = span(animation);
        Self {
            start: animation.frame_start as f32,
            end: animation.frame_end as f32,
            frame: animation.frame,
            lo,
            hi,
        }
    }
}

/// Frame-to-pixel mapping of the track.
#[derive(Clone, Copy, Debug)]
struct Map {
    left: f32,
    width: f32,
    lo: f32,
    hi: f32,
}

impl Map {
    fn new(bounds: Bounds<Pixels>, timing: Timing) -> Self {
        Self {
            left: f32::from(bounds.left()) + TRACK_INSET,
            width: (f32::from(bounds.size.width) - TRACK_INSET * 2.).max(1.),
            lo: timing.lo,
            hi: timing.hi,
        }
    }
    fn x(&self, frame: f32) -> f32 {
        self.left + (frame - self.lo) / (self.hi - self.lo) * self.width
    }
    fn frame(&self, x: f32) -> f32 {
        self.lo + (x - self.left) / self.width * (self.hi - self.lo)
    }
    fn per_frame(&self) -> f32 {
        self.width / (self.hi - self.lo)
    }
}

/// Ruler label spacing: 1, 2, 5, 10, 20, 50... frames, at least `min_px` apart.
fn tick_step(per_frame: f32, min_px: f32) -> f32 {
    let mut step = 1.;
    for _ in 0..12 {
        for factor in [1., 2., 5.] {
            if step * factor * per_frame >= min_px {
                return step * factor;
            }
        }
        step *= 10.;
    }
    step
}

// ---------------------------------------------------------------------------
// Painting helpers.

fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
    Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
}

fn polygon(window: &mut Window, points: &[(f32, f32)], color: Hsla) {
    let mut path = PathBuilder::fill();
    path.move_to(point(px(points[0].0), px(points[0].1)));
    for p in &points[1..] {
        path.line_to(point(px(p.0), px(p.1)));
    }
    path.close();
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn polyline(window: &mut Window, points: &[(f32, f32)], color: Hsla, width: f32) {
    if points.len() < 2 {
        return;
    }
    let mut path = PathBuilder::stroke(px(width));
    path.move_to(point(px(points[0].0), px(points[0].1)));
    for p in &points[1..] {
        path.line_to(point(px(p.0), px(p.1)));
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

/// A key: `size` across, filled `ink`, edged `edge` so keys stay distinct
/// from what they overlap.
fn paint_key(window: &mut Window, x: f32, y: f32, size: f32, shape: Shape, ink: Hsla, edge: Hsla) {
    let r = size * 0.5;
    match shape {
        Shape::Diamond => {
            let o = r + 1.2;
            polygon(
                window,
                &[(x, y - o), (x + o, y), (x, y + o), (x - o, y)],
                edge,
            );
            polygon(
                window,
                &[(x, y - r), (x + r, y), (x, y + r), (x - r, y)],
                ink,
            );
        }
        Shape::Square | Shape::Notched => {
            let s = r * 0.82;
            window.paint_quad(fill(
                rect(x - s - 1., y - s - 1., s * 2. + 2., s * 2. + 2.),
                edge,
            ));
            window.paint_quad(fill(rect(x - s, y - s, s * 2., s * 2.), ink));
            if shape == Shape::Notched {
                // A step cut out of the upper right corner.
                window.paint_quad(fill(rect(x, y - s, s, s * 0.9), edge));
            }
        }
    }
}

fn label_font() -> Font {
    let mut face = font(FONT_UI);
    face.features = FontFeatures(std::sync::Arc::new(vec![("tnum".into(), 1)]));
    face
}

#[derive(Clone, Copy, PartialEq)]
enum Align {
    Left,
    Center,
}

#[allow(clippy::too_many_arguments)]
fn paint_text(
    window: &mut Window,
    cx: &mut App,
    text: &str,
    x: f32,
    y: f32,
    size: f32,
    color: Hsla,
    align: Align,
) {
    let run = TextRun {
        len: text.len(),
        font: label_font(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window.text_system().shape_line(
        SharedString::from(text.to_owned()),
        px(size),
        &[run],
        None,
    );
    let width = f32::from(line.width);
    let x = match align {
        Align::Left => x,
        Align::Center => x - width * 0.5,
    };
    let _ = line.paint(
        point(px(x), px(y)),
        px(size + 3.),
        TextAlign::Left,
        None,
        window,
        cx,
    );
}

/// Compact number for labels.
fn short_number(value: f32) -> String {
    let text = if value.abs() >= 100. {
        format!("{value:.0}")
    } else if value.abs() >= 10. {
        format!("{value:.1}")
    } else {
        format!("{value:.2}")
    };
    text.replace('-', "\u{2212}")
}

// ---------------------------------------------------------------------------
// Glyphs drawn in place (transport and the record toggle).

#[derive(Clone, Copy, PartialEq)]
enum Glyph {
    Play,
    Pause,
    JumpStart,
    JumpEnd,
    PreviousKey,
    NextKey,
    Record,
}

fn glyph(kind: Glyph, color: u32, side: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let c = hex(color);
            let x = f32::from(bounds.left());
            let y = f32::from(bounds.top());
            let s = side;
            let tri = |window: &mut Window, x0: f32, right: bool| {
                let (a, b) = if right {
                    (x0, x0 + s * 0.42)
                } else {
                    (x0 + s * 0.42, x0)
                };
                polygon(
                    window,
                    &[(a, y + s * 0.2), (b, y + s * 0.5), (a, y + s * 0.8)],
                    c,
                );
            };
            let bar = |window: &mut Window, x0: f32| {
                window.paint_quad(fill(rect(x0, y + s * 0.2, s * 0.13, s * 0.6), c));
            };
            let diamond = |window: &mut Window, cx0: f32| {
                let r = s * 0.2;
                let cy = y + s * 0.5;
                polygon(
                    window,
                    &[(cx0, cy - r), (cx0 + r, cy), (cx0, cy + r), (cx0 - r, cy)],
                    c,
                );
            };
            match kind {
                Glyph::Play => tri(window, x + s * 0.32, true),
                Glyph::Pause => {
                    bar(window, x + s * 0.28);
                    bar(window, x + s * 0.58);
                }
                Glyph::JumpStart => {
                    bar(window, x + s * 0.2);
                    tri(window, x + s * 0.36, false);
                }
                Glyph::JumpEnd => {
                    tri(window, x + s * 0.22, true);
                    bar(window, x + s * 0.67);
                }
                Glyph::PreviousKey => {
                    tri(window, x + s * 0.1, false);
                    diamond(window, x + s * 0.72);
                }
                Glyph::NextKey => {
                    diamond(window, x + s * 0.28);
                    tri(window, x + s * 0.48, true);
                }
                Glyph::Record => {
                    let r = s * 0.27;
                    window.paint_quad(
                        fill(rect(x + s * 0.5 - r, y + s * 0.5 - r, r * 2., r * 2.), c)
                            .corner_radii(px(r)),
                    );
                }
            }
        },
    )
    .size(px(side))
    .flex_shrink_0()
}

fn transport_button(
    t: Colors,
    id: &'static str,
    kind: Glyph,
    command: AnimCommand,
    cx: &mut Context<Studio>,
) -> Stateful<Div> {
    button_base(t, id, Tone::Ghost, H_SM)
        .w(px(H_SM))
        .child(glyph(kind, t.text_muted, 16.))
        .tooltip(tip(t, command.label(), shortcut(command)))
        .on_click(cx.listener(move |s, _, window, cx| {
            cx.stop_propagation();
            s.execute(Command::Anim(command), window, cx);
        }))
}

fn shortcut(command: AnimCommand) -> Option<&'static str> {
    Some(command.shortcut()).filter(|shortcut| !shortcut.is_empty())
}

/// A small curve thumbnail of an ease preset.
fn ease_thumb(preset: EasePreset, color: u32, w: f32, h: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let x0 = f32::from(bounds.left()) + 2.;
            let y0 = f32::from(bounds.top()) + 3.;
            let (iw, ih) = (w - 4., h - 6.);
            let points: Vec<(f32, f32)> = (0..=28)
                .map(|i| {
                    let t = i as f32 / 28.;
                    (x0 + t * iw, y0 + ih - preset.sample(t) * ih)
                })
                .collect();
            polyline(window, &points, hex(color), 1.5);
        },
    )
    .w(px(w))
    .h(px(h))
    .flex_shrink_0()
}

// ---------------------------------------------------------------------------
// The strip.

/// What the track canvas paints for one visible row.
struct RowPaint {
    marks: Vec<Mark>,
    kind: u8,
    highlighted: bool,
}

/// The strip where `ui::render` mounts it: shown while the scene is
/// animated, or as toggled with ⌥T.
pub(crate) fn mounted(s: &Studio, t: Colors, cx: &mut Context<Studio>) -> Option<AnyElement> {
    s.timeline_visible()
        .then(|| timeline_dock(s, t, cx).into_any_element())
}

/// The timeline strip, `DOCK_HEIGHT` tall.
pub(crate) fn timeline_dock(s: &Studio, t: Colors, cx: &mut Context<Studio>) -> impl IntoElement {
    let recording = s.anim.autokey;
    let rows = dock_rows(&s.scene, &s.anim.dock);
    let show_curves = !s.anim.dock.curves_hidden && !rows.is_empty();
    let full = show_curves && s.anim.dock.curves_full;
    let body = DOCK_HEIGHT - HEADER_H;
    col()
        .id("timeline-dock")
        .relative()
        .w_full()
        .h(px(DOCK_HEIGHT))
        .flex_shrink_0()
        .bg(rgb(t.surface))
        .border_t(px(if recording { 2. } else { 1. }))
        .border_color(rgb(if recording { t.danger } else { t.hairline }))
        .on_hover(cx.listener(|s, hovered: &bool, _, _| s.anim.dock.hovered = *hovered))
        .child(header(s, t, cx))
        .child(
            row()
                .flex_1()
                .min_h(px(0.))
                .items_start()
                .border_t_1()
                .border_color(rgb(t.hairline))
                .when(!full, |d| {
                    d.child(names(s, t, &rows, cx))
                        .child(vrule(t, body).bg(rgb(t.hairline)))
                        .child(track(s, t, &rows, cx))
                })
                .when(show_curves && !full, |d| d.child(divider(t, body, cx)))
                .when(show_curves, |d| d.child(curve_view(s, t, full, cx))),
        )
        .when(s.anim.dock.menu, |d| d.child(ease_menu(s, t, cx)))
        .when(s.anim.dock.drag.is_some(), |d| d.child(drag_listener(cx)))
}

fn header(s: &Studio, t: Colors, cx: &mut Context<Studio>) -> impl IntoElement {
    let animation = &s.scene.animation;
    let recording = s.anim.autokey;
    let playing = s.is_playing();
    let frame = animation.frame;
    let seconds = (frame - animation.frame_start as f32) / animation.fps;
    let record = row()
        .id("timeline-record")
        .h(px(H_SM))
        .gap(px(SP_1_5))
        .pl(px(2.))
        .pr(px(if recording { SP_2 + 2. } else { 2. }))
        .rounded_full()
        .cursor_pointer()
        // The one record signal besides the strip's top edge: a soft wash,
        // not a solid red block beside the red X axis.
        .when(recording, |d| {
            d.bg(tint(t.danger, 0.14))
                .hover(move |d| d.bg(tint(t.danger, 0.2)))
        })
        .when(!recording, |d| d.hover(|d| d.bg(rgb(t.control_hover))))
        .child(
            div()
                .size(px(H_SM - 4.))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .when(!recording, |d| {
                    d.border_1().border_color(rgb(t.border_strong))
                })
                .child(glyph(Glyph::Record, t.danger, H_SM - 6.)),
        )
        .child(
            div()
                .text_size(px(TEXT_SM))
                .when(recording, |d| {
                    d.font_weight(WEIGHT_SEMIBOLD)
                        .text_color(rgb(t.text))
                        .child("Recording")
                })
                .when(!recording, |d| {
                    d.text_color(rgb(t.text_muted)).child("Record")
                }),
        )
        .tooltip(tip_detail(
            t,
            if recording {
                "Stop recording"
            } else {
                "Record keys"
            },
            "While recording, every change at the playhead becomes a key",
            None,
        ))
        .on_click(cx.listener(|s, _, window, cx| {
            cx.stop_propagation();
            s.execute(Command::Anim(AnimCommand::ToggleAutokey), window, cx);
        }));
    let readout = |label: &'static str, value: String| {
        row()
            .gap(px(SP_1_5))
            .flex_shrink_0()
            .child(
                div()
                    .text_size(px(TEXT_SM))
                    .text_color(rgb(t.text_muted))
                    .child(label),
            )
            .child(
                row()
                    .h(px(H_XS + 2.))
                    .px(px(SP_2))
                    .rounded(px(R_SM))
                    .bg(rgb(t.field))
                    .tabular()
                    .text_size(px(TEXT_MD))
                    .font_weight(WEIGHT_MEDIUM)
                    .text_color(rgb(t.text))
                    .child(value),
            )
    };
    let frame_text = if frame.fract().abs() < 1.0e-3 {
        format!("{frame:.0}")
    } else {
        format!("{frame:.1}")
    };
    let selection_preset = s
        .anim
        .dock
        .selection
        .iter()
        .next()
        .and_then(|key| {
            s.scene
                .animation
                .curve(key.object, &key.path)?
                .keys
                .iter()
                .find(|k| frame_id(k.frame) == key.frame)
                .copied()
        })
        .and_then(|key| EasePreset::of(&key));
    let count = s.anim.dock.selection.len();
    let ease_label: SharedString = match (count, selection_preset) {
        (0, _) => "Interpolation".into(),
        (_, Some(preset)) => preset.label().into(),
        (_, None) => "Custom".into(),
    };
    let menu_open = s.anim.dock.menu;
    let animated = animation.has_keys();
    row()
        .h(px(HEADER_H))
        .flex_shrink_0()
        .px(px(SP_2))
        .gap(px(SP_2))
        .child(record)
        .child(vrule(t, 16.))
        .child(
            row()
                .gap(px(2.))
                .child(transport_button(
                    t,
                    "timeline-start",
                    Glyph::JumpStart,
                    AnimCommand::JumpStart,
                    cx,
                ))
                .child(transport_button(
                    t,
                    "timeline-previous-key",
                    Glyph::PreviousKey,
                    AnimCommand::PreviousKey,
                    cx,
                ))
                .child(transport_button(
                    t,
                    "timeline-play",
                    if playing { Glyph::Pause } else { Glyph::Play },
                    AnimCommand::TogglePlay,
                    cx,
                ))
                .child(transport_button(
                    t,
                    "timeline-next-key",
                    Glyph::NextKey,
                    AnimCommand::NextKey,
                    cx,
                ))
                .child(transport_button(
                    t,
                    "timeline-end",
                    Glyph::JumpEnd,
                    AnimCommand::JumpEnd,
                    cx,
                )),
        )
        .child(vrule(t, 16.))
        .child(readout("Frame", frame_text))
        .child(
            div()
                .tabular()
                .text_size(px(TEXT_SM))
                .text_color(rgb(t.text_faint))
                .child(format!("{seconds:.2} s")),
        )
        .child(readout(
            "Range",
            format!("{} - {}", animation.frame_start, animation.frame_end),
        ))
        .child(
            div()
                .text_size(px(TEXT_SM))
                .text_color(rgb(t.text_muted))
                .child(if animation.fps.fract() == 0. {
                    format!("{:.0} fps", animation.fps)
                } else {
                    format!("{:.2} fps", animation.fps)
                }),
        )
        .child(spacer())
        .when(count > 0, |d| {
            d.child(
                div()
                    .text_size(px(TEXT_SM))
                    .text_color(rgb(t.text_muted))
                    .child(format!(
                        "{count} key{} selected",
                        if count == 1 { "" } else { "s" }
                    )),
            )
        })
        // Interpolation and curves act on keys: hidden until there are some.
        .when(animated, |d| {
            d.child(
                button_base(
                    t,
                    "timeline-ease",
                    if menu_open {
                        Tone::Selected
                    } else {
                        Tone::Secondary
                    },
                    H_SM,
                )
                .px(px(SP_2))
                .text_size(px(TEXT_MD))
                .when_some(selection_preset, |d, preset| {
                    d.child(ease_thumb(preset, t.text_muted, 22., 16.))
                })
                .child(ease_label)
                .child(super::components::keycap(t, "T"))
                .tooltip(tip_detail(
                    t,
                    "Interpolation",
                    "Easing and handles of the selected keys",
                    Some("T"),
                ))
                .on_click(cx.listener(|s, _, _, cx| {
                    cx.stop_propagation();
                    s.anim.dock.menu = !s.anim.dock.menu;
                    cx.notify();
                })),
            )
        })
        .when(animated, |d| {
            d.child(
                button_base(
                    t,
                    "timeline-curves",
                    if s.anim.dock.curves_hidden {
                        Tone::Ghost
                    } else {
                        Tone::Selected
                    },
                    H_SM,
                )
                .px(px(SP_2))
                .text_size(px(TEXT_MD))
                .child("Curves")
                .tooltip(tip(t, "Show the curve of the selected channel", None))
                .on_click(cx.listener(|s, _, _, cx| {
                    cx.stop_propagation();
                    s.anim.dock.curves_hidden = !s.anim.dock.curves_hidden;
                    cx.notify();
                })),
            )
        })
        .child(
            button_base(t, "timeline-hide", Tone::Ghost, H_SM)
                .w(px(H_SM))
                .child(super::assets::icon(
                    super::assets::Icon::Close,
                    ICON_SM,
                    t.text_muted,
                ))
                .tooltip(tip(
                    t,
                    "Hide the timeline",
                    shortcut(AnimCommand::ToggleTimeline),
                ))
                .on_click(cx.listener(|s, _, window, cx| {
                    cx.stop_propagation();
                    s.execute(Command::Anim(AnimCommand::ToggleTimeline), window, cx);
                })),
        )
}

fn row_label(s: &Studio, kind: &RowKind) -> (SharedString, Option<usize>) {
    match kind {
        RowKind::Summary => ("Summary".into(), None),
        RowKind::Object(id) => (
            s.scene
                .object(*id)
                .map(|o| o.name.clone())
                .unwrap_or_default()
                .into(),
            None,
        ),
        RowKind::Group(_, stem) => {
            let label = channel_label(stem);
            (label.into(), None)
        }
        RowKind::Channel(_, path) => match component_stem(path) {
            Some((_, index)) => (
                path.rsplit('.').next().unwrap_or("").to_uppercase().into(),
                Some(index),
            ),
            None => (channel_label(path).into(), None),
        },
    }
}

fn names(s: &Studio, t: Colors, rows: &[RowKind], cx: &mut Context<Studio>) -> impl IntoElement {
    let dock = &s.anim.dock;
    let animated = rows
        .iter()
        .filter(|row| matches!(row, RowKind::Object(_)))
        .count();
    let channels: usize = s
        .scene
        .animation
        .actions
        .iter()
        .map(|action| action.curves.len())
        .sum();
    let selected = s.selected_ids();
    let mut list = col().w_full();
    for (index, kind) in rows.iter().enumerate().skip(dock.scroll).take(VISIBLE_ROWS) {
        let (label, axis) = row_label(s, kind);
        let depth = match kind {
            RowKind::Summary | RowKind::Object(_) => 0.,
            RowKind::Group(..) => 1.,
            RowKind::Channel(_, path) if component_stem(path).is_some() => 2.,
            RowKind::Channel(..) => 1.,
        };
        let expandable = matches!(kind, RowKind::Object(_) | RowKind::Group(..));
        let open = match kind {
            RowKind::Object(id) => dock.expanded.contains(id),
            RowKind::Group(id, stem) => dock.groups.contains(&(*id, stem.clone())),
            _ => false,
        };
        let highlighted = match kind {
            RowKind::Object(id) => selected.contains(id),
            RowKind::Channel(id, path) => dock.channel.as_ref() == Some(&(*id, path.clone())),
            _ => false,
        };
        let strong = matches!(kind, RowKind::Summary | RowKind::Object(_));
        let toggle_kind = kind.clone();
        let click_kind = kind.clone();
        let keys = row_curves(&s.scene, kind)
            .iter()
            .map(|(_, curve)| curve.keys.len())
            .sum::<usize>();
        list = list.child(
            row()
                .id(("timeline-row", index))
                .h(px(ROW))
                .w_full()
                .pl(px(SP_2 + depth * 14.))
                .pr(px(SP_2))
                .gap(px(SP_1_5))
                .when(matches!(kind, RowKind::Summary), |d| d.bg(rgb(t.raised)))
                .when(highlighted, |d| d.bg(rgb(t.accent_soft)))
                .when(!highlighted, |d| d.hover(|d| d.bg(rgb(t.control_hover))))
                .cursor_pointer()
                .child(
                    div()
                        .id(("timeline-row-toggle", index))
                        .size(px(14.))
                        .flex_shrink_0()
                        .when(expandable, |d| {
                            d.child(super::assets::icon(
                                if open {
                                    super::assets::Icon::ChevronDown
                                } else {
                                    super::assets::Icon::ChevronRight
                                },
                                12.,
                                t.text_faint,
                            ))
                            .on_click(cx.listener(
                                move |s, _, _, cx| {
                                    cx.stop_propagation();
                                    s.toggle_dock_row(&toggle_kind, cx);
                                },
                            ))
                        }),
                )
                .when_some(axis, |d, axis| {
                    d.child(
                        div()
                            .w(px(3.))
                            .h(px(12.))
                            .rounded_full()
                            .bg(rgb(t.axis[axis.min(2)])),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(TEXT_MD))
                        .when(strong, |d| d.font_weight(WEIGHT_MEDIUM))
                        .text_color(rgb(if highlighted {
                            t.accent_text
                        } else if strong {
                            t.text
                        } else {
                            t.text_muted
                        }))
                        .child(label),
                )
                .child(
                    div()
                        .tabular()
                        .text_size(px(TEXT_XS + 1.))
                        .text_color(rgb(t.text_faint))
                        .child(format!("{keys}")),
                )
                .on_click(cx.listener(move |s, _, _, cx| {
                    s.click_dock_row(&click_kind, cx);
                })),
        );
    }
    col()
        .w(px(NAMES_W))
        .h_full()
        .flex_shrink_0()
        .overflow_hidden()
        .child(
            row()
                .h(px(RULER_H))
                .px(px(SP_2))
                .gap(px(SP_1_5))
                .border_b_1()
                .border_color(rgb(t.hairline))
                .text_size(px(TEXT_SM))
                .font_weight(WEIGHT_MEDIUM)
                .text_color(rgb(t.text_muted))
                .child(if animated == 0 {
                    "No keys yet".to_owned()
                } else {
                    format!("Channels · {channels}",)
                })
                .child(spacer())
                .when(animated > 0, |d| d.child("Keys")),
        )
        .child(list)
}

fn track(s: &Studio, t: Colors, rows: &[RowKind], cx: &mut Context<Studio>) -> impl IntoElement {
    let dock = &s.anim.dock;
    let timing = Timing::of(&s.scene.animation);
    let selected = s.selected_ids();
    let paints: Vec<RowPaint> = rows
        .iter()
        .skip(dock.scroll)
        .take(VISIBLE_ROWS)
        .map(|kind| {
            let curves = row_curves(&s.scene, kind);
            let marks = row_marks(&curves, &dock.selection);
            RowPaint {
                marks,
                kind: match kind {
                    RowKind::Summary => 0,
                    RowKind::Object(_) => 1,
                    RowKind::Group(..) => 2,
                    RowKind::Channel(..) => 3,
                },
                highlighted: match kind {
                    RowKind::Object(id) => selected.contains(id),
                    RowKind::Channel(id, path) => {
                        dock.channel.as_ref() == Some(&(*id, path.clone()))
                    }
                    _ => false,
                },
            }
        })
        .collect();
    let empty = rows.is_empty();
    let marquee = match &dock.drag {
        Some(DockDrag::Marquee { start, current, .. }) => Some((*start, *current)),
        _ => None,
    };
    let delta = match &dock.drag {
        Some(DockDrag::Keys { delta, .. }) if *delta != 0 => Some(*delta),
        _ => None,
    };
    let bounds_cell = dock.track.clone();
    div()
        .id("timeline-track")
        .relative()
        .flex_1()
        .min_w(px(0.))
        .h_full()
        .overflow_hidden()
        .cursor(CursorStyle::Arrow)
        .child(
            canvas(
                move |bounds, _, _| bounds_cell.set(bounds),
                move |bounds, _, window, cx| {
                    paint_track(window, cx, bounds, t, timing, &paints, marquee, delta);
                },
            )
            .absolute()
            .inset_0()
            .size_full(),
        )
        .when(empty, |d| {
            d.child(
                col()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(RULER_H))
                    .bottom_0()
                    .items_center()
                    .justify_center()
                    .gap(px(SP_1))
                    .child(
                        div()
                            .text_size(px(TEXT_MD))
                            .text_color(rgb(t.text_muted))
                            .child("Nothing is animated yet"),
                    )
                    .child(
                        div()
                            .text_size(px(TEXT_SM))
                            .text_color(rgb(t.text_faint))
                            .child("Press I over any value to add a key, or turn on Record"),
                    ),
            )
        })
        .on_mouse_down(MouseButton::Left, cx.listener(Studio::dock_mouse_down))
        .on_scroll(cx.listener(Studio::dock_scroll))
}

#[allow(clippy::too_many_arguments)]
fn paint_track(
    window: &mut Window,
    cx: &mut App,
    bounds: Bounds<Pixels>,
    t: Colors,
    timing: Timing,
    rows: &[RowPaint],
    marquee: Option<(Point<Pixels>, Point<Pixels>)>,
    delta: Option<i32>,
) {
    let map = Map::new(bounds, timing);
    let left = f32::from(bounds.left());
    let top = f32::from(bounds.top());
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let bottom = top + height;
    let rows_top = top + RULER_H;
    let (start, end) = (timing.start, timing.end);
    // Out of range frames sit in shade.
    let shade = tint(t.sunken, if t.dark { 0.55 } else { 0.35 });
    let range_left = map.x(start).max(left);
    let range_right = map.x(end).min(left + width);
    if range_left > left {
        window.paint_quad(fill(rect(left, top, range_left - left, height), shade));
    }
    if range_right < left + width {
        window.paint_quad(fill(
            rect(range_right, top, left + width - range_right, height),
            shade,
        ));
    }
    // Rows.
    for (index, row) in rows.iter().enumerate() {
        let y = rows_top + index as f32 * ROW;
        if row.kind == 0 {
            window.paint_quad(fill(rect(left, y, width, ROW), tint(t.raised, 0.7)));
        }
        if row.highlighted {
            window.paint_quad(fill(rect(left, y, width, ROW), tint(t.accent_soft, 0.55)));
        }
        window.paint_quad(fill(
            rect(left, y + ROW - 1., width, 1.),
            tint(t.hairline, 0.6),
        ));
    }
    // Grid at the ruler's labelled frames.
    let step = tick_step(map.per_frame(), 56.);
    let first = (map.lo / step).ceil() * step;
    let mut frame = first;
    while frame <= map.hi {
        let x = map.x(frame).round();
        window.paint_quad(fill(
            rect(x, rows_top, 1., bottom - rows_top),
            tint(t.hairline, 0.55),
        ));
        frame += step;
    }
    // Keys. Rows carry only keys and holds; the curve view draws motion.
    for (index, row) in rows.iter().enumerate() {
        let y = rows_top + index as f32 * ROW;
        let mid = y + ROW * 0.5;
        let size = if row.kind <= 1 { 11. } else { 10. };
        for (k, mark) in row.marks.iter().enumerate() {
            if mark.holds
                && let Some(next) = row.marks.get(k + 1)
            {
                let (a, b) = (map.x(mark.frame), map.x(next.frame));
                window.paint_quad(fill(
                    rect(a, mid - 1., b - a, 2.),
                    hex(if mark.selected && next.selected {
                        t.accent
                    } else {
                        t.text_faint
                    }),
                ));
            }
        }
        for mark in &row.marks {
            let x = map.x(mark.frame);
            if x < left - 6. || x > left + width + 6. {
                continue;
            }
            let ink = if mark.selected {
                hex(t.accent)
            } else {
                hex(t.text_muted)
            };
            paint_key(window, x, mid, size, mark.shape, ink, hex(t.surface));
        }
    }
    // Ruler.
    window.paint_quad(fill(rect(left, top, width, RULER_H), hex(t.surface)));
    if range_left > left {
        window.paint_quad(fill(rect(left, top, range_left - left, RULER_H), shade));
    }
    if range_right < left + width {
        window.paint_quad(fill(
            rect(range_right, top, left + width - range_right, RULER_H),
            shade,
        ));
    }
    window.paint_quad(fill(
        rect(left, top + RULER_H - 1., width, 1.),
        hex(t.hairline),
    ));
    let minor = (step / 5.).max(1.);
    let mut frame = (map.lo / minor).ceil() * minor;
    while frame <= map.hi {
        let x = map.x(frame).round();
        let major = (frame / step).round() * step == frame;
        let h = if major { 7. } else { 3. };
        window.paint_quad(fill(
            rect(x, top + RULER_H - 1. - h, 1., h),
            hex(if major { t.text_faint } else { t.border_strong }),
        ));
        if major {
            paint_text(
                window,
                cx,
                &format!("{frame:.0}"),
                x,
                top + 3.,
                TEXT_SM,
                hex(t.text_muted),
                Align::Center,
            );
        }
        frame += minor;
    }
    // The playback range: a bar along the ruler's foot with grips.
    let bar_y = top + RULER_H - 4.;
    window.paint_quad(
        fill(
            rect(range_left, bar_y, range_right - range_left, 3.),
            hex(t.border_strong),
        )
        .corner_radii(px(1.5)),
    );
    for x in [map.x(start), map.x(end)] {
        window.paint_quad(
            fill(rect(x - 2.5, bar_y - 4., 5., 9.), hex(t.text_muted)).corner_radii(px(1.5)),
        );
    }
    // Marquee.
    if let Some((a, b)) = marquee {
        let (x0, x1) = (f32::from(a.x.min(b.x)), f32::from(a.x.max(b.x)));
        let (y0, y1) = (f32::from(a.y.min(b.y)), f32::from(a.y.max(b.y)));
        window.paint_quad(
            fill(rect(x0, y0, x1 - x0, y1 - y0), tint(t.accent, 0.08))
                .border_widths(px(1.))
                .border_color(hex(t.accent)),
        );
    }
    // Playhead: the text color, never an axis, accent or record color.
    let ink = t.text;
    let x = map.x(timing.frame).round();
    window.paint_quad(fill(rect(x, top + 2., 1., bottom - top - 2.), hex(ink)));
    let label = if timing.frame.fract().abs() < 1.0e-3 {
        format!("{:.0}", timing.frame)
    } else {
        format!("{:.1}", timing.frame)
    };
    let tab_w = (label.len() as f32 * 7. + 12.).max(28.);
    window.paint_quad(
        fill(rect(x - tab_w * 0.5, top + 3., tab_w, 18.), hex(ink)).corner_radii(px(R_XS + 1.)),
    );
    paint_text(
        window,
        cx,
        &label,
        x + 0.5,
        top + 5.,
        TEXT_SM,
        hex(t.surface),
        Align::Center,
    );
    if let Some(delta) = delta {
        paint_text(
            window,
            cx,
            &format!("{}{delta} frames", if delta > 0 { "+" } else { "" }),
            x + tab_w * 0.5 + 6.,
            top + 5.,
            TEXT_SM,
            hex(t.accent_text),
            Align::Left,
        );
    }
}

/// The divider between the dope sheet and the curve view: a hairline with a
/// wider grab area that resizes the curve view.
fn divider(t: Colors, height: f32, cx: &mut Context<Studio>) -> impl IntoElement {
    div()
        .id("timeline-curves-divider")
        .w(px(5.))
        .mx(px(-2.))
        .h(px(height))
        .flex_shrink_0()
        .flex()
        .justify_center()
        .cursor(CursorStyle::ResizeLeftRight)
        .group("timeline-divider")
        .child(
            div()
                .w(px(1.))
                .h_full()
                .bg(rgb(t.hairline))
                .group_hover("timeline-divider", move |d| d.bg(rgb(t.border_strong))),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|s, event: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                s.anim.dock.drag = Some(DockDrag::Split {
                    origin: f32::from(event.position.x),
                    width: s.anim.dock.curves_width(),
                });
                cx.notify();
            }),
        )
}

/// The lite curve view: one channel over the track's frames, with its keys,
/// the selected keys' handles and the playhead.
fn curve_view(s: &Studio, t: Colors, full: bool, cx: &mut Context<Studio>) -> impl IntoElement {
    let dock = &s.anim.dock;
    let channel = dock
        .channel
        .clone()
        .filter(|(id, path)| s.scene.animation.curve(*id, path).is_some())
        .or_else(|| {
            let id = s.selected?;
            let curve = s.scene.animation.action(id)?.curves.first()?;
            Some((id, curve.path.clone()))
        })
        .or_else(|| {
            let action = s.scene.animation.actions.first()?;
            Some((action.object, action.curves.first()?.path.clone()))
        });
    let timing = Timing::of(&s.scene.animation);
    let data = channel.as_ref().and_then(|(id, path)| {
        let curve = s.scene.animation.curve(*id, path)?.clone();
        let selected: Vec<bool> = curve
            .keys
            .iter()
            .map(|key| dock.selection.contains(&KeyRef::new(*id, path, key.frame)))
            .collect();
        let object = s
            .scene
            .object(*id)
            .map(|o| o.name.clone())
            .unwrap_or_default();
        Some((curve, selected, object, path.clone()))
    });
    let title: SharedString = data
        .as_ref()
        .map(|(_, _, object, path)| format!("{object} · {}", channel_label(path)))
        .unwrap_or_else(|| "No channel".into())
        .into();
    let value = data
        .as_ref()
        .map(|(curve, ..)| short_number(curve.evaluate(timing.frame)))
        .unwrap_or_default();
    let axis = data
        .as_ref()
        .and_then(|(_, _, _, path)| component_stem(path).map(|(_, index)| index));
    let width = dock.curves_width();
    col()
        .when(full, |d| d.flex_1().min_w(px(0.)))
        .when(!full, |d| d.w(px(width)).flex_shrink_0())
        .h_full()
        .child(
            row()
                .h(px(RULER_H))
                .pl(px(SP_2))
                .pr(px(2.))
                .gap(px(SP_1_5))
                .border_b_1()
                .border_color(rgb(t.hairline))
                .when_some(axis, |d, axis| {
                    d.child(
                        div()
                            .w(px(3.))
                            .h(px(12.))
                            .rounded_full()
                            .bg(rgb(t.axis[axis.min(2)])),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(TEXT_SM))
                        .text_color(rgb(t.text_muted))
                        .child(title),
                )
                .child(
                    div()
                        .tabular()
                        .text_size(px(TEXT_SM))
                        .font_weight(WEIGHT_MEDIUM)
                        .text_color(rgb(t.text))
                        .child(value),
                )
                .child(
                    button_base(t, "timeline-curves-full", Tone::Ghost, H_XS)
                        .w(px(H_XS))
                        .child(super::assets::icon(
                            if full {
                                super::assets::Icon::Collapse
                            } else {
                                super::assets::Icon::Expand
                            },
                            12.,
                            t.text_muted,
                        ))
                        .tooltip(tip(
                            t,
                            if full {
                                "Show the dope sheet beside the curves"
                            } else {
                                "Expand the curves to the full timeline"
                            },
                            None,
                        ))
                        .on_click(cx.listener(|s, _, _, cx| {
                            cx.stop_propagation();
                            s.anim.dock.curves_full = !s.anim.dock.curves_full;
                            cx.notify();
                        })),
                ),
        )
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, cx| {
                    window.paint_quad(fill(bounds, hex(t.sunken)));
                    if let Some((curve, selected, _, path)) = &data {
                        paint_curve(window, cx, bounds, t, timing, curve, selected, path);
                    }
                },
            )
            .flex_1()
            .w_full(),
        )
}

#[allow(clippy::too_many_arguments)]
fn paint_curve(
    window: &mut Window,
    cx: &mut App,
    bounds: Bounds<Pixels>,
    t: Colors,
    timing: Timing,
    curve: &FCurve,
    selected: &[bool],
    path: &str,
) {
    // A gutter on the left keeps the value labels clear of the curve, and a
    // foot holds the frame labels.
    let inner = Bounds::new(
        bounds.origin + point(px(28.), px(12.)),
        size(
            bounds.size.width - px(32.),
            bounds.size.height - px(12. + GRAPH_FOOT + 6.),
        ),
    );
    let map = Map::new(inner, timing);
    let samples: Vec<(f32, f32)> = (0..=((map.width / 2.) as usize).max(2))
        .map(|i| {
            let x = map.left + i as f32 * 2.;
            (x, curve.evaluate(map.frame(x)))
        })
        .collect();
    let mut lo = samples.iter().map(|s| s.1).fold(f32::MAX, f32::min);
    let mut hi = samples.iter().map(|s| s.1).fold(f32::MIN, f32::max);
    for key in curve.keys.iter() {
        lo = lo.min(key.value);
        hi = hi.max(key.value);
    }
    if hi - lo < 1.0e-4 {
        lo -= 0.5;
        hi += 0.5;
    }
    let pad = (hi - lo) * 0.08;
    let (lo, hi) = (lo - pad, hi + pad);
    let top = f32::from(inner.top());
    let h = f32::from(inner.size.height);
    let y = |v: f32| top + h - (v - lo) / (hi - lo) * h;
    let left = f32::from(bounds.left());
    let width = f32::from(bounds.size.width);
    // Range shade and value guides.
    let shade = tint(t.surface, if t.dark { 0.45 } else { 0.6 });
    let (a, b) = (map.x(timing.start), map.x(timing.end));
    if a > left {
        window.paint_quad(fill(
            rect(
                left,
                f32::from(bounds.top()),
                a - left,
                f32::from(bounds.size.height),
            ),
            shade,
        ));
    }
    if b < left + width {
        window.paint_quad(fill(
            rect(
                b,
                f32::from(bounds.top()),
                left + width - b,
                f32::from(bounds.size.height),
            ),
            shade,
        ));
    }
    for (value, label) in [(hi - pad, true), ((hi + lo) * 0.5, false), (lo + pad, true)] {
        let gy = y(value).round();
        window.paint_quad(fill(rect(left, gy, width, 1.), tint(t.hairline, 0.8)));
        if label {
            paint_text(
                window,
                cx,
                &short_number(value),
                left + 4.,
                gy - 13.,
                TEXT_XS,
                hex(t.text_faint),
                Align::Left,
            );
        }
    }
    // Frames along the foot, on the dope sheet's steps.
    let foot = f32::from(bounds.bottom()) - GRAPH_FOOT;
    window.paint_quad(fill(rect(left, foot, width, 1.), tint(t.hairline, 0.8)));
    let step = tick_step(map.per_frame(), 44.);
    let mut frame = (map.lo / step).ceil() * step;
    while frame <= map.hi {
        let x = map.x(frame).round();
        window.paint_quad(fill(
            rect(
                x,
                f32::from(bounds.top()),
                1.,
                foot - f32::from(bounds.top()),
            ),
            tint(t.hairline, 0.45),
        ));
        paint_text(
            window,
            cx,
            &format!("{frame:.0}"),
            x,
            foot + 3.,
            TEXT_XS,
            hex(t.text_faint),
            Align::Center,
        );
        frame += step;
    }
    let color = component_stem(path).map_or(t.accent, |(_, index)| t.axis[index.min(2)]);
    let points: Vec<(f32, f32)> = samples.iter().map(|(x, v)| (*x, y(*v))).collect();
    polyline(window, &points, hex(color), 1.75);
    // Handles of selected Bezier keys.
    for (key, on) in curve.keys.iter().zip(selected) {
        if !*on || key.interpolation != Interpolation::Bezier {
            continue;
        }
        let k = (map.x(key.frame), y(key.value));
        for handle in [key.left, key.right] {
            let h = (map.x(handle.frame), y(handle.value));
            polyline(window, &[k, h], tint(t.text_muted, 0.8), 1.);
            window.paint_quad(
                fill(rect(h.0 - 2.5, h.1 - 2.5, 5., 5.), hex(t.text_muted)).corner_radii(px(2.5)),
            );
        }
    }
    for (key, on) in curve.keys.iter().zip(selected) {
        let ink = if *on { hex(t.accent) } else { hex(t.text) };
        paint_key(
            window,
            map.x(key.frame),
            y(key.value),
            8.,
            shape_of(key.interpolation),
            ink,
            hex(t.sunken),
        );
    }
    let ink = t.text;
    let x = map.x(timing.frame).round();
    window.paint_quad(fill(
        rect(
            x,
            f32::from(bounds.top()),
            1.,
            f32::from(bounds.size.height),
        ),
        tint(ink, 0.7),
    ));
    let v = y(curve.evaluate(timing.frame));
    window.paint_quad(fill(rect(x - 3., v - 3., 7., 7.), hex(ink)).corner_radii(px(3.5)));
}

fn ease_menu(s: &Studio, t: Colors, cx: &mut Context<Studio>) -> impl IntoElement {
    let current = s.anim.dock.selection.iter().next().and_then(|key| {
        s.scene
            .animation
            .curve(key.object, &key.path)?
            .keys
            .iter()
            .find(|k| frame_id(k.frame) == key.frame)
            .copied()
    });
    let preset = current.as_ref().and_then(EasePreset::of);
    let handles = current.map(|key| key.left.kind);
    let tile = |p: EasePreset, cx: &mut Context<Studio>| {
        let on = preset == Some(p);
        col()
            .id(SharedString::from(format!("ease-{}", p.label())))
            .w(px(84.))
            .p(px(SP_1_5))
            .gap(px(SP_1))
            .items_center()
            .rounded(px(R_SM))
            .cursor_pointer()
            .when(on, |d| d.bg(rgb(t.accent_soft)))
            .when(!on, |d| d.hover(|d| d.bg(rgb(t.control_hover))))
            .child(div().rounded(px(R_XS)).bg(rgb(t.sunken)).child(ease_thumb(
                p,
                if on { t.accent_text } else { t.text },
                40.,
                24.,
            )))
            .child(
                div()
                    .text_size(px(TEXT_SM))
                    .text_color(rgb(if on { t.accent_text } else { t.text_muted }))
                    .child(p.label()),
            )
            .on_click(cx.listener(move |s, _, window, cx| {
                cx.stop_propagation();
                s.anim.dock.menu = false;
                s.execute(Command::Anim(AnimCommand::Ease(p)), window, cx);
            }))
    };
    let mut grid = div()
        .flex()
        .flex_wrap()
        .w(px(3. * 84. + 2. * SP_1))
        .gap(px(SP_1));
    for p in EasePreset::ALL {
        grid = grid.child(tile(p, cx));
    }
    let mut handle_row = row().gap(px(2.)).flex_wrap();
    for kind in HandleType::ALL {
        let on = handles == Some(kind);
        handle_row = handle_row.child(
            button_base(
                t,
                SharedString::from(format!("handles-{}", kind.label())),
                if on { Tone::Selected } else { Tone::Ghost },
                H_XS + 2.,
            )
            .px(px(SP_1_5))
            .text_size(px(TEXT_SM))
            .child(kind.label())
            .on_click(cx.listener(move |s, _, window, cx| {
                cx.stop_propagation();
                s.anim.dock.menu = false;
                s.execute(Command::Anim(AnimCommand::Handles(kind)), window, cx);
            })),
        );
    }
    let count = s.anim.dock.selection.len();
    col()
        .id("timeline-ease-menu")
        .absolute()
        // Above the strip, its right edge over the interpolation button's
        // (after the close button and Curves).
        .right(px(SP_2 + H_SM + SP_2 + 60. + SP_2))
        .bottom(px(DOCK_HEIGHT + SP_1))
        .p(px(SP_2))
        .gap(px(SP_2))
        .rounded(px(R_MD))
        .bg(rgb(t.overlay))
        .border_1()
        .border_color(rgb(t.border))
        .shadow(elevation(t, 2))
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            row().child(
                div()
                    .text_size(px(TEXT_SM))
                    .font_weight(WEIGHT_MEDIUM)
                    .text_color(rgb(t.text_muted))
                    .child(if count == 0 {
                        "Easing of the selection's keys".to_owned()
                    } else {
                        format!("Easing of {count} key{}", if count == 1 { "" } else { "s" })
                    }),
            ),
        )
        .child(grid)
        .child(
            div()
                .text_size(px(TEXT_SM))
                .font_weight(WEIGHT_MEDIUM)
                .text_color(rgb(t.text_muted))
                .child("Smooth key handles"),
        )
        .child(handle_row)
}

fn drag_listener(cx: &mut Context<Studio>) -> impl IntoElement {
    let on_move = cx.listener(Studio::dock_mouse_move);
    let on_up = cx.listener(Studio::dock_mouse_up);
    canvas(
        |_, _, _| (),
        move |_, _, window, _| {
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

// ---------------------------------------------------------------------------
// Inspector decorations.

/// How a field's key diamond draws.
#[derive(Clone, Copy, PartialEq)]
enum Fill {
    Hollow,
    Half,
    Full,
}

/// Key state of an animatable inspector field: a diamond in its left slot
/// and a matching wash. On an animated object every keyable field shows a
/// hollow diamond; animated fields a half-filled one; a key on this frame a
/// filled one; an edit not yet keyed a filled amber one. Also tracks the
/// hovered field for `I`.
pub(crate) fn decorate_field(
    field: Stateful<Div>,
    t: Colors,
    s: &Studio,
    f: Field,
    active: bool,
    cx: &mut Context<Studio>,
) -> Stateful<Div> {
    let field = field.on_hover(cx.listener(move |s, hovered: &bool, _, _| {
        s.anim.hover_field(f, *hovered);
    }));
    let (ink, shape, wash) = match s.field_key_state(f) {
        Some(KeyState::Animated) => (t.accent, Fill::Half, Some(mix(t.field, t.accent, 0.12))),
        Some(KeyState::Keyed) => (t.accent, Fill::Full, Some(mix(t.field, t.accent, 0.18))),
        Some(KeyState::Changed) => (t.warning, Fill::Full, Some(mix(t.field, t.warning, 0.22))),
        None if s.field_keyable(f) => (t.text_faint, Fill::Hollow, None),
        None => return field,
    };
    let edge = wash.unwrap_or(t.field);
    field
        .pl(px(SP_2 + 10.))
        .when_some(wash.filter(|_| !active), |d, wash| d.bg(rgb(wash)))
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let x = f32::from(bounds.left()) + 5.;
                    let y = f32::from(bounds.top()) + f32::from(bounds.size.height) * 0.5;
                    const SIZE: f32 = 9.;
                    if shape == Fill::Full {
                        paint_key(window, x, y, SIZE, Shape::Diamond, hex(ink), hex(edge));
                        return;
                    }
                    paint_key(window, x, y, SIZE, Shape::Diamond, hex(ink), hex(edge));
                    paint_key(
                        window,
                        x,
                        y,
                        SIZE - 3.4,
                        Shape::Diamond,
                        hex(edge),
                        hex(edge),
                    );
                    if shape == Fill::Half {
                        let r = SIZE * 0.5;
                        polygon(window, &[(x - r, y), (x + r, y), (x, y + r)], hex(ink));
                    }
                },
            )
            .absolute()
            .left(px(4.))
            .top_0()
            .bottom_0()
            .w(px(11.)),
        )
}

/// `a` moved toward `b` by `amount`, as an opaque color.
fn mix(a: u32, b: u32, amount: f32) -> u32 {
    let channel = |shift: u32| {
        let (x, y) = (((a >> shift) & 0xff) as f32, ((b >> shift) & 0xff) as f32);
        ((x + (y - x) * amount).round() as u32).min(255) << shift
    };
    channel(16) | channel(8) | channel(0)
}

// ---------------------------------------------------------------------------
// Input.

impl Studio {
    fn track_map(&self) -> (Map, Bounds<Pixels>) {
        let bounds = self.anim.dock.track.get();
        (Map::new(bounds, Timing::of(&self.scene.animation)), bounds)
    }

    fn toggle_dock_row(&mut self, kind: &RowKind, cx: &mut Context<Self>) {
        let dock = &mut self.anim.dock;
        match kind {
            RowKind::Object(id) => {
                if !dock.expanded.remove(id) {
                    dock.expanded.insert(*id);
                }
            }
            RowKind::Group(id, stem) => {
                let entry = (*id, stem.clone());
                if !dock.groups.remove(&entry) {
                    dock.groups.insert(entry);
                }
            }
            _ => {}
        }
        cx.notify();
    }

    fn click_dock_row(&mut self, kind: &RowKind, cx: &mut Context<Self>) {
        match kind {
            RowKind::Object(id) => {
                self.select_objects([*id].into_iter().collect(), Some(*id));
                self.invalidate(false, cx);
            }
            RowKind::Group(id, stem) => {
                if let Some(curve) = self
                    .scene
                    .animation
                    .action(*id)
                    .and_then(|a| a.curves.iter().find(|c| c.path.starts_with(stem.as_str())))
                {
                    self.anim.dock.channel = Some((*id, curve.path.clone()));
                }
                self.toggle_dock_row(kind, cx);
            }
            RowKind::Channel(id, path) => {
                self.anim.dock.channel = Some((*id, path.clone()));
                cx.notify();
            }
            RowKind::Summary => {}
        }
    }

    fn dock_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let rows = dock_rows(&self.scene, &self.anim.dock).len();
        let dy = f32::from(event.delta.pixel_delta(px(ROW)).y);
        let max = rows.saturating_sub(VISIBLE_ROWS);
        let step = (dy.abs() / ROW).ceil().max(1.) as usize;
        let scroll = &mut self.anim.dock.scroll;
        if dy < 0. {
            *scroll = (*scroll + step).min(max);
        } else if dy > 0. {
            *scroll = scroll.saturating_sub(step);
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// The row index under `y`, if it is a row.
    fn dock_row_at(&self, y: f32) -> Option<usize> {
        let top = f32::from(self.anim.dock.track.get().top()) + RULER_H;
        (y >= top).then(|| self.anim.dock.scroll + ((y - top) / ROW) as usize)
    }

    fn dock_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        cx.stop_propagation();
        self.anim.dock.menu = false;
        let (map, bounds) = self.track_map();
        let (x, y) = (f32::from(event.position.x), f32::from(event.position.y));
        let animation = &self.scene.animation;
        if y < f32::from(bounds.top()) + RULER_H {
            let near_foot = y > f32::from(bounds.top()) + RULER_H - 12.;
            let start = map.x(animation.frame_start as f32);
            let end = map.x(animation.frame_end as f32);
            if near_foot && ((x - start).abs() < 6. || (x - end).abs() < 6.) {
                self.anim.dock.drag = Some(DockDrag::Range {
                    end: (x - end).abs() < (x - start).abs(),
                    before: Box::new(self.scene.clone()),
                });
            } else {
                self.execute_scrub(map.frame(x), cx);
                self.anim.dock.drag = Some(DockDrag::Scrub);
            }
            cx.notify();
            return;
        }
        let rows = dock_rows(&self.scene, &self.anim.dock);
        let hit = self
            .dock_row_at(y)
            .and_then(|index| rows.get(index))
            .and_then(|kind| {
                let curves = row_curves(&self.scene, kind);
                let marks = row_marks(&curves, &self.anim.dock.selection);
                let mark = marks
                    .iter()
                    .map(|mark| (mark, (map.x(mark.frame) - x).abs()))
                    .filter(|(_, distance)| *distance <= KEY_HIT)
                    .min_by(|a, b| a.1.total_cmp(&b.1))?
                    .0
                    .clone();
                Some((
                    kind.clone(),
                    row_keys_at(&curves, frame_id(mark.frame)),
                    mark,
                ))
            });
        if let Some((kind, keys, mark)) = hit {
            let dock = &mut self.anim.dock;
            if event.modifiers.shift {
                if mark.selected {
                    for key in &keys {
                        dock.selection.remove(key);
                    }
                } else {
                    dock.selection.extend(keys);
                }
            } else if !mark.selected {
                dock.selection = keys.into_iter().collect();
            }
            if let RowKind::Channel(id, path) = &kind {
                dock.channel = Some((*id, path.clone()));
            }
            dock.drag = Some(DockDrag::Keys {
                origin: x,
                delta: 0,
                before: Box::new(self.scene.clone()),
            });
            self.status = format!(
                "Frame {} · drag to move, T for easing, Delete to remove",
                short_number(mark.frame)
            );
        } else {
            self.anim.dock.drag = Some(DockDrag::Marquee {
                start: event.position,
                current: event.position,
                additive: event.modifiers.shift,
            });
        }
        cx.notify();
    }

    fn execute_scrub(&mut self, frame: f32, cx: &mut Context<Self>) {
        self.stop_playback();
        self.go_to_frame(frame.round(), cx);
    }

    fn dock_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let (map, track) = self.track_map();
        let curves_width = self.anim.dock.curves_width();
        let Some(drag) = self.anim.dock.drag.as_mut() else {
            return;
        };
        let x = f32::from(event.position.x);
        match drag {
            DockDrag::Split { origin, width } => {
                // The track gives up what the curve view takes, down to its
                // least width.
                let room = f32::from(track.size.width) + curves_width - TRACK_MIN;
                let wanted = (*width - (x - *origin)).clamp(GRAPH_MIN, room.max(GRAPH_MIN));
                self.anim.dock.curves_width = Some(wanted.round());
                cx.notify();
            }
            DockDrag::Scrub => {
                let frame = map.frame(x).round();
                self.go_to_frame(frame, cx);
            }
            DockDrag::Marquee { current, .. } => {
                *current = event.position;
                cx.notify();
            }
            DockDrag::Range { end, .. } => {
                let end = *end;
                let frame = map.frame(x).round() as i32;
                let animation = &mut self.scene.animation;
                if end {
                    animation.frame_end = frame.max(animation.frame_start);
                } else {
                    animation.frame_start = frame.min(animation.frame_end);
                }
                cx.notify();
            }
            DockDrag::Keys {
                origin,
                delta,
                before,
            } => {
                let moved = ((x - *origin) / map.per_frame()).round() as i32;
                if moved == *delta {
                    return;
                }
                *delta = moved;
                let mut animation = before.animation.clone();
                move_keys(&mut animation, &self.anim.dock.selection, moved as f32);
                self.scene.animation = animation;
                self.reevaluate(cx);
            }
        }
        cx.stop_propagation();
    }

    fn dock_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.anim.dock.drag.take() else {
            return;
        };
        match drag {
            DockDrag::Scrub | DockDrag::Split { .. } => {}
            DockDrag::Range { before, .. } => {
                if before.animation != self.scene.animation {
                    self.history.checkpoint(&before);
                    self.dirty = true;
                    let animation = &self.scene.animation;
                    self.status = format!(
                        "Playback range {} to {}",
                        animation.frame_start, animation.frame_end
                    );
                }
            }
            DockDrag::Keys { delta, before, .. } => {
                if delta != 0 {
                    self.history.checkpoint(&before);
                    self.dirty = true;
                    let shift = i64::from(delta) * 1000;
                    self.anim.dock.selection = std::mem::take(&mut self.anim.dock.selection)
                        .into_iter()
                        .map(|key| KeyRef {
                            frame: key.frame + shift,
                            ..key
                        })
                        .collect();
                    self.status = format!(
                        "Moved {} key{} by {delta} frame{}",
                        self.anim.dock.selection.len(),
                        if self.anim.dock.selection.len() == 1 {
                            ""
                        } else {
                            "s"
                        },
                        if delta.abs() == 1 { "" } else { "s" }
                    );
                }
            }
            DockDrag::Marquee {
                start,
                current,
                additive,
            } => {
                let (map, _) = self.track_map();
                let (x0, x1) = (
                    f32::from(start.x.min(current.x)),
                    f32::from(start.x.max(current.x)),
                );
                let (y0, y1) = (
                    f32::from(start.y.min(current.y)),
                    f32::from(start.y.max(current.y)),
                );
                if !additive {
                    self.anim.dock.selection.clear();
                }
                if x1 - x0 > 2. || y1 - y0 > 2. {
                    let rows = dock_rows(&self.scene, &self.anim.dock);
                    let top = f32::from(self.anim.dock.track.get().top()) + RULER_H;
                    let mut picked = Vec::new();
                    for (index, kind) in rows
                        .iter()
                        .enumerate()
                        .skip(self.anim.dock.scroll)
                        .take(VISIBLE_ROWS)
                    {
                        let row_top = top + (index - self.anim.dock.scroll) as f32 * ROW;
                        let mid = row_top + ROW * 0.5;
                        if mid < y0 || mid > y1 {
                            continue;
                        }
                        let curves = row_curves(&self.scene, kind);
                        for (object, curve) in &curves {
                            for key in &curve.keys {
                                let x = map.x(key.frame);
                                if x >= x0 && x <= x1 {
                                    picked.push(KeyRef::new(*object, &curve.path, key.frame));
                                }
                            }
                        }
                    }
                    self.anim.dock.selection.extend(picked);
                }
            }
        }
        cx.notify();
    }

    fn delete_selected_keys(&mut self, cx: &mut Context<Self>) {
        if self.anim.dock.selection.is_empty() {
            self.status = "Select keys to delete".into();
            cx.notify();
            return;
        }
        let before = self.scene.clone();
        let mut removed = 0;
        for key in std::mem::take(&mut self.anim.dock.selection) {
            if let Some(curve) = self
                .scene
                .animation
                .action_mut(key.object)
                .and_then(|action| action.curve_mut(&key.path))
                && curve.remove(key.frame as f32 / 1000.)
            {
                removed += 1;
            }
        }
        self.scene.animation.prune();
        if removed > 0 {
            self.history.checkpoint(&before);
            self.dirty = true;
        }
        self.status = format!(
            "Deleted {removed} key{}",
            if removed == 1 { "" } else { "s" }
        );
        self.reevaluate(cx);
    }

    fn copy_keys(&mut self, cx: &mut Context<Self>) {
        let keys: Vec<(u64, String, f32, Keyframe)> = self
            .anim
            .dock
            .selection
            .iter()
            .filter_map(|key| {
                let curve = self.scene.animation.curve(key.object, &key.path)?;
                let found = curve.keys.iter().find(|k| frame_id(k.frame) == key.frame)?;
                Some((key.object, key.path.clone(), found.frame, *found))
            })
            .collect();
        if keys.is_empty() {
            self.status = "Select keys to copy".into();
            cx.notify();
            return;
        }
        let first = keys.iter().map(|k| k.2).fold(f32::MAX, f32::min);
        self.anim.dock.clipboard = keys
            .into_iter()
            .map(|(object, path, frame, key)| (object, path, frame - first, key))
            .collect();
        self.status = format!(
            "Copied {} key{} · {} pastes at the playhead",
            self.anim.dock.clipboard.len(),
            if self.anim.dock.clipboard.len() == 1 {
                ""
            } else {
                "s"
            },
            crate::platform_shortcut("⌘V", "Ctrl+V")
        );
        cx.notify();
    }

    fn paste_keys(&mut self, cx: &mut Context<Self>) {
        let clipboard = self.anim.dock.clipboard.clone();
        if clipboard.is_empty() {
            self.status = "Copy keys first".into();
            cx.notify();
            return;
        }
        let sources: BTreeSet<u64> = clipboard.iter().map(|k| k.0).collect();
        // Keys copied from one object paste onto the selected object.
        let target = (sources.len() == 1).then_some(self.selected).flatten();
        let frame = self.scene.animation.frame.round();
        let before = self.scene.clone();
        let mut pasted = BTreeSet::new();
        for (object, path, offset, key) in clipboard {
            let object = target.unwrap_or(object);
            if animation::channel_value(&self.scene, object, &path).is_err() {
                continue;
            }
            let at = frame + offset;
            self.scene
                .animation
                .action_entry(object)
                .curve_entry(&path)
                .insert(at, key.value, Some(key));
            pasted.insert(KeyRef::new(object, &path, at));
        }
        if pasted.is_empty() {
            self.status = "Those channels do not exist on the selection".into();
            cx.notify();
            return;
        }
        self.history.checkpoint(&before);
        self.dirty = true;
        self.status = format!(
            "Pasted {} key{} at frame {frame}",
            pasted.len(),
            if pasted.len() == 1 { "" } else { "s" }
        );
        self.anim.dock.selection = pasted;
        self.reevaluate(cx);
    }

    fn select_all_keys(&mut self, cx: &mut Context<Self>) {
        let mut all = BTreeSet::new();
        for action in &self.scene.animation.actions {
            for curve in &action.curves {
                for key in &curve.keys {
                    all.insert(KeyRef::new(action.object, &curve.path, key.frame));
                }
            }
        }
        self.anim.dock.selection = all;
        cx.notify();
    }

    /// Keys while the pointer is over the timeline. Returns whether used.
    pub(crate) fn dock_key(&mut self, key: &str, mods: Modifiers, cx: &mut Context<Self>) -> bool {
        if mods.alt {
            return false;
        }
        match key {
            "t" => {
                self.anim.dock.menu = !self.anim.dock.menu;
                cx.notify();
            }
            "escape" if self.anim.dock.menu => {
                self.anim.dock.menu = false;
                cx.notify();
            }
            "escape" => {
                self.anim.dock.selection.clear();
                cx.notify();
            }
            "delete" | "backspace" | "x" => self.delete_selected_keys(cx),
            "a" => self.select_all_keys(cx),
            _ => return false,
        }
        true
    }

    /// ⌘C, ⌘V and ⌘A over the timeline.
    pub(crate) fn dock_clipboard_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        match key {
            "c" => self.copy_keys(cx),
            "v" => self.paste_keys(cx),
            "a" => self.select_all_keys(cx),
            _ => return false,
        }
        true
    }
}

/// Move the `selection`'s keys by `delta` frames. A moved key replaces an
/// unselected key it lands on.
fn move_keys(animation: &mut Animation, selection: &BTreeSet<KeyRef>, delta: f32) {
    for action in &mut animation.actions {
        for curve in &mut action.curves {
            let (moved, rest): (Vec<Keyframe>, Vec<Keyframe>) =
                curve.keys.iter().copied().partition(|key| {
                    selection.contains(&KeyRef::new(action.object, &curve.path, key.frame))
                });
            if moved.is_empty() {
                continue;
            }
            let moved: Vec<Keyframe> = moved
                .into_iter()
                .map(|mut key| {
                    key.frame += delta;
                    key.left.frame += delta;
                    key.right.frame += delta;
                    key
                })
                .collect();
            let mut keys: Vec<Keyframe> = rest
                .into_iter()
                .filter(|key| moved.iter().all(|m| (m.frame - key.frame).abs() >= 0.01))
                .collect();
            keys.extend(moved);
            keys.sort_by(|a, b| a.frame.total_cmp(&b.frame));
            curve.keys = keys;
            curve.recalc_handles();
        }
    }
}

#[cfg(test)]
mod tests {
    // Not a glob import: `gpui::*` brings its own `test` attribute.
    use super::{
        KeyRef, RowKind, TimelineDockState, dock_rows, frame_id, move_keys, row_curves,
        row_keys_at, row_marks, tick_step,
    };
    use meshmallow_core::animation::{self, KeyOptions};
    use meshmallow_core::{Primitive, Scene};
    use std::collections::BTreeSet;

    fn keyed() -> (Scene, u64) {
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Cube);
        for (frame, x) in [(1., 0.), (24., 2.), (48., 2.)] {
            animation::insert_key(
                &mut scene,
                id,
                "transform.translation.x",
                frame,
                x,
                KeyOptions::default(),
            )
            .unwrap();
            animation::insert_key(
                &mut scene,
                id,
                "transform.rotation.z",
                frame,
                frame,
                KeyOptions::default(),
            )
            .unwrap();
        }
        (scene, id)
    }

    #[test]
    fn rows_expand_into_groups_and_components() {
        let (scene, id) = keyed();
        let mut dock = TimelineDockState::default();
        assert_eq!(
            dock_rows(&scene, &dock),
            [RowKind::Summary, RowKind::Object(id)]
        );
        dock.reveal(&scene, id);
        assert_eq!(
            dock_rows(&scene, &dock),
            [
                RowKind::Summary,
                RowKind::Object(id),
                RowKind::Group(id, "transform.translation".into()),
                RowKind::Channel(id, "transform.translation.x".into()),
                RowKind::Group(id, "transform.rotation".into()),
            ]
        );
    }

    #[test]
    fn marks_merge_frames_and_show_holds() {
        let (scene, id) = keyed();
        let curves = row_curves(
            &scene,
            &RowKind::Channel(id, "transform.translation.x".into()),
        );
        let marks = row_marks(&curves, &BTreeSet::new());
        assert_eq!(marks.len(), 3);
        assert!(!marks[0].holds && marks[1].holds);
        let object = row_curves(&scene, &RowKind::Object(id));
        let selection: BTreeSet<KeyRef> = row_keys_at(&object, frame_id(24.)).into_iter().collect();
        assert_eq!(selection.len(), 2);
        let marks = row_marks(&object, &selection);
        assert!(marks[1].selected && !marks[0].selected);
        // The rotation changes over the hold, so the object row does not hold.
        assert!(!marks[1].holds);
    }

    #[test]
    fn moving_keys_replaces_what_they_land_on() {
        let (mut scene, id) = keyed();
        let selection: BTreeSet<KeyRef> = [KeyRef::new(id, "transform.translation.x", 1.)]
            .into_iter()
            .collect();
        move_keys(&mut scene.animation, &selection, 23.);
        let curve = scene
            .animation
            .curve(id, "transform.translation.x")
            .unwrap();
        let frames: Vec<f32> = curve.keys.iter().map(|k| k.frame).collect();
        assert_eq!(frames, [24., 48.]);
        assert_eq!(curve.keys[0].value, 0.);
    }

    #[test]
    fn ruler_steps_follow_zoom() {
        assert_eq!(tick_step(10., 56.), 10.);
        assert_eq!(tick_step(3., 56.), 20.);
        assert_eq!(tick_step(60., 56.), 1.);
        assert_eq!(tick_step(0.2, 56.), 500.);
    }
}
