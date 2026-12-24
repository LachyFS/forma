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
//! keys means the value holds. The Curves view swaps the key rows for the
//! curves of the active channel's group on the same ruler, with Bezier
//! handles to drag.
use super::components::{
    FieldMark, Tone, button_base, col, numeric_field, row, segment, segmented, spacer, tip,
    tip_detail, vrule,
};
use super::tokens::*;
use crate::anim::{AnimCommand, KeyState, RangeProp, channel_label};
use crate::app::{Command, Field, Studio};
use crate::props::Prop;
use crate::theme::Colors;
use gpui::{prelude::*, *};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use supersolid_core::Scene;
use supersolid_core::animation::{
    self, Action, Animation, EasePreset, FCurve, HandleType, Interpolation, KeyOptions, Keyframe,
};

/// Height of the strip.
pub(crate) const DOCK_HEIGHT: f32 = 248.;
const HEADER_H: f32 = 32.;
const RULER_H: f32 = 24.;
const ROW: f32 = 22.;
const NAMES_W: f32 = 220.;
/// Room above and below the curves.
const GRAPH_PAD: f32 = 14.;
/// Pointer distance that still hits a Bezier handle.
const HANDLE_HIT: f32 = 6.;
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
    /// A Bezier handle in the curve view.
    Handle {
        object: u64,
        path: String,
        key: usize,
        right: bool,
        before: Box<Scene>,
    },
    /// Keys in the curve view, by whole frames and by value.
    CurveKeys {
        origin: Point<Pixels>,
        keys: BTreeSet<KeyRef>,
        frames: i32,
        value: f32,
        before: Box<Scene>,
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
    /// The track shows curves in place of key rows, on the same ruler.
    pub curves: bool,
    /// The curve view's value range, held while a key or handle is dragged
    /// so the curve does not slide under the pointer.
    range_lock: Option<(f32, f32)>,
    /// The frames across the track, held while a range handle or keys are
    /// dragged. The range and the outermost keys set the ruler's scale, so a
    /// ruler that followed them would change what each further pointer move
    /// means and run away.
    span_lock: Option<(f32, f32)>,
    /// The interpolation popover.
    pub menu: bool,
    /// The strip's bounds from the last paint, empty while it is hidden:
    /// with the pointer inside, T, Delete and ⌘C / ⌘V act on keys.
    pub strip: Rc<Cell<Bounds<Pixels>>>,
    clipboard: Vec<(u64, String, f32, Keyframe)>,
    drag: Option<DockDrag>,
    scroll: usize,
    /// Track bounds from the last paint, for hit testing.
    track: Rc<Cell<Bounds<Pixels>>>,
}

impl TimelineDockState {
    /// Whether a drag keeps the scene it began with, to go on from or to
    /// record for undo.
    pub(crate) fn holds_earlier_scene(&self) -> bool {
        !matches!(
            self.drag,
            None | Some(DockDrag::Scrub | DockDrag::Marquee { .. })
        )
    }

    /// Forget what names objects and keys of a document being replaced. The
    /// copied keys stay, so they can be pasted into the next one.
    pub(crate) fn forget_document(&mut self) {
        self.expanded.clear();
        self.groups.clear();
        self.selection.clear();
        self.channel = None;
        self.range_lock = None;
        self.span_lock = None;
        self.menu = false;
        self.drag = None;
        self.scroll = 0;
    }

    /// After undo or redo replaced the keys of `before`: drop the selected
    /// keys of the curves that changed. A key is known by its frame alone,
    /// so once keys have moved another one can stand where a picked key was.
    pub(crate) fn forget_changed_keys(&mut self, before: &Animation, now: &Animation) {
        // Most steps change no key, and thousands of keys can be picked.
        if self.selection.is_empty() || before.actions == now.actions {
            return;
        }
        let now: HashMap<u64, &Action> = now
            .actions
            .iter()
            .map(|action| (action.object, action))
            .collect();
        let mut changed: HashSet<(u64, &str)> = HashSet::new();
        for action in &before.actions {
            let now = now.get(&action.object);
            for curve in &action.curves {
                if now.and_then(|now| now.curve(&curve.path)) != Some(curve) {
                    changed.insert((action.object, curve.path.as_str()));
                }
            }
        }
        self.selection
            .retain(|key| !changed.contains(&(key.object, key.path.as_str())));
    }

    fn timing(&self, animation: &Animation) -> Timing {
        let mut timing = Timing::of(animation);
        if let Some((lo, hi)) = self.span_lock {
            (timing.lo, timing.hi) = (lo, hi);
        }
        timing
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

    /// Show `path`'s curve in the curve view with its key at `frame`
    /// selected (captures).
    pub(crate) fn show_curve(&mut self, object: u64, path: &str, frame: f32) {
        self.curves = true;
        self.channel = Some((object, path.to_owned()));
        self.selection = [KeyRef::new(object, path, frame)].into_iter().collect();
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
pub(crate) fn component_stem(path: &str) -> Option<(&str, usize)> {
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

/// The channel the curve view centres on: the one picked in the list, else
/// the selected object's first, else the first animated one.
fn active_channel(
    scene: &Scene,
    dock: &TimelineDockState,
    selected: Option<u64>,
) -> Option<(u64, String)> {
    let animation = &scene.animation;
    dock.channel
        .clone()
        .filter(|(id, path)| animation.curve(*id, path).is_some())
        .or_else(|| {
            let id = selected?;
            Some((id, animation.action(id)?.curves.first()?.path.clone()))
        })
        .or_else(|| {
            let action = animation.actions.first()?;
            Some((action.object, action.curves.first()?.path.clone()))
        })
}

/// The channels the curve view draws for `active`: every component of its
/// group (Location X, Y and Z), with `active` last so it draws on top.
fn shown_paths(scene: &Scene, object: u64, active: &str) -> Vec<String> {
    let mut paths: Vec<String> = match component_stem(active) {
        Some((stem, _)) => scene
            .animation
            .action(object)
            .map(|action| {
                action
                    .curves
                    .iter()
                    .filter(|curve| {
                        curve.path != active
                            && component_stem(&curve.path).is_some_and(|(s, _)| s == stem)
                    })
                    .map(|curve| curve.path.clone())
                    .collect()
            })
            .unwrap_or_default(),
        None => Vec::new(),
    };
    paths.push(active.to_owned());
    paths
}

/// Values the curve view spans for `curves` over frames `lo..hi`: every
/// sample, key and Bezier handle, padded, so every handle can be grabbed.
fn value_range(curves: &[&FCurve], lo: f32, hi: f32) -> (f32, f32) {
    let (mut min, mut max) = (f32::MAX, f32::MIN);
    let mut take = |v: f32| {
        if v.is_finite() {
            min = min.min(v);
            max = max.max(v);
        }
    };
    for curve in curves {
        for i in 0..=96 {
            take(curve.evaluate(lo + (hi - lo) * i as f32 / 96.));
        }
        for key in &curve.keys {
            take(key.value);
            if key.interpolation == Interpolation::Bezier {
                take(key.left.value);
                take(key.right.value);
            }
        }
    }
    if min > max {
        return (-1., 1.);
    }
    if max - min < 1.0e-4 {
        min -= 0.5;
        max += 0.5;
    }
    let pad = (max - min) * 0.06;
    (min - pad, max + pad)
}

/// Value-to-pixel mapping of the curve view, below the ruler.
#[derive(Clone, Copy, Debug)]
struct ValueMap {
    top: f32,
    height: f32,
    lo: f32,
    hi: f32,
}

impl ValueMap {
    fn new(track: Bounds<Pixels>, (lo, hi): (f32, f32)) -> Self {
        Self {
            top: f32::from(track.top()) + RULER_H + GRAPH_PAD,
            height: (f32::from(track.size.height) - RULER_H - GRAPH_PAD * 2.).max(1.),
            lo,
            hi,
        }
    }
    fn y(&self, value: f32) -> f32 {
        self.top + self.height - (value - self.lo) / (self.hi - self.lo) * self.height
    }
    fn value(&self, y: f32) -> f32 {
        self.lo + (self.top + self.height - y) / self.height * (self.hi - self.lo)
    }
}

/// Value grid spacing: 1, 2 or 5 times a power of ten, at least `min_px`
/// apart.
fn value_step(per_unit: f32, min_px: f32) -> f32 {
    if !per_unit.is_finite() || per_unit <= 0. {
        return 1.;
    }
    let exponent = (min_px / per_unit).log10().floor() as i32;
    for power in [exponent, exponent + 1] {
        for factor in [1., 2., 5.] {
            let step = factor * 10f32.powi(power);
            if step * per_unit >= min_px {
                return step;
            }
        }
    }
    10f32.powi(exponent + 2)
}

/// A value grid label: as many decimals as the grid step needs.
fn grid_number(value: f32, step: f32) -> String {
    let decimals = (-step.log10() - 1.0e-4).ceil().clamp(0., 4.) as usize;
    let value = if value.abs() < step * 0.01 { 0. } else { value };
    format!("{value:.decimals$}").replace('-', "\u{2212}")
}

/// Move the `right` (or left) handle of key `index` to `frame` and `value`,
/// as Blender's graph editor does: automatic handles turn aligned and
/// vector handles free, the handle stays on its side of the key, and an
/// aligned partner turns to stay in line, keeping its length.
pub(crate) fn drag_handle(
    curve: &mut FCurve,
    index: usize,
    right: bool,
    frame: f32,
    value: f32,
) -> bool {
    let Some(key) = curve.keys.get_mut(index) else {
        return false;
    };
    for handle in [&mut key.left, &mut key.right] {
        handle.kind = match handle.kind {
            HandleType::Auto | HandleType::AutoClamped => HandleType::Aligned,
            kind => kind,
        };
    }
    let (frame0, value0) = (key.frame, key.value);
    let (moved, other) = if right {
        (&mut key.right, &mut key.left)
    } else {
        (&mut key.left, &mut key.right)
    };
    if moved.kind == HandleType::Vector {
        moved.kind = HandleType::Free;
    }
    moved.frame = if right {
        frame.max(frame0)
    } else {
        frame.min(frame0)
    };
    moved.value = value;
    if moved.kind == HandleType::Aligned && other.kind == HandleType::Aligned {
        let length = |f: f32, v: f32| ((f - frame0).powi(2) + (v - value0).powi(2)).sqrt();
        let (a, b) = (
            length(moved.frame, moved.value),
            length(other.frame, other.value),
        );
        if a > 1.0e-5 {
            let scale = b / a;
            other.frame = frame0 + (frame0 - moved.frame) * scale;
            other.value = value0 + (value0 - moved.value) * scale;
        }
    }
    curve.recalc_handles();
    true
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

/// What the curve view paints.
struct CurvePaint {
    /// Curves and their colors, the active one last.
    curves: Vec<(FCurve, u32)>,
    /// Whether each key of the active curve is selected.
    selected: Vec<bool>,
    range: (f32, f32),
}

/// What the track shows under the ruler.
enum Lanes {
    Keys(Vec<RowPaint>),
    Curves(Option<CurvePaint>),
}

/// The Bezier handles that shape the curve: a key's right handle when its
/// segment is Bezier, its left one when the segment before it is.
fn live_handles(curve: &FCurve) -> Vec<(usize, bool)> {
    let keys = &curve.keys;
    let mut handles = Vec::new();
    for (index, key) in keys.iter().enumerate() {
        if index > 0 && keys[index - 1].interpolation == Interpolation::Bezier {
            handles.push((index, false));
        }
        if index + 1 < keys.len() && key.interpolation == Interpolation::Bezier {
            handles.push((index, true));
        }
    }
    handles
}

/// The strip where `ui::render` mounts it: shown while the scene is
/// animated, or as toggled with ⌥T. Runs for every frame, so it also clears
/// what the last frame laid out: a strip or a value field that is gone no
/// longer takes keys.
pub(crate) fn mounted(s: &Studio, t: Colors, cx: &mut Context<Studio>) -> Option<AnyElement> {
    s.anim.fields.borrow_mut().clear();
    s.anim.dock.strip.set(Bounds::default());
    s.timeline_visible()
        .then(|| timeline_dock(s, t, cx).into_any_element())
}

/// The timeline strip, `DOCK_HEIGHT` tall.
pub(crate) fn timeline_dock(s: &Studio, t: Colors, cx: &mut Context<Studio>) -> impl IntoElement {
    let recording = s.anim.autokey;
    let rows = dock_rows(&s.scene, &s.anim.dock);
    let body = DOCK_HEIGHT - HEADER_H;
    let strip = s.anim.dock.strip.clone();
    col()
        .id("timeline-dock")
        .relative()
        .w_full()
        .h(px(DOCK_HEIGHT))
        .flex_shrink_0()
        .bg(rgb(t.surface))
        .border_t(px(if recording { 2. } else { 1. }))
        .border_color(rgb(if recording { t.danger } else { t.hairline }))
        .child(
            canvas(move |bounds, _, _| strip.set(bounds), |_, _, _, _| {})
                .absolute()
                .inset_0()
                .size_full(),
        )
        .child(header(s, t, cx))
        .child(
            row()
                .flex_1()
                .min_h(px(0.))
                .items_start()
                .border_t_1()
                .border_color(rgb(t.hairline))
                .child(names(s, t, &rows, cx))
                .child(vrule(t, body).bg(rgb(t.hairline)))
                .child(track(s, t, &rows, cx)),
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
    let range_field = |id: &'static str, prop: RangeProp, tooltip, cx: &mut Context<Studio>| {
        let field = Field::Prop(Prop::Range(prop));
        numeric_field(t, s, id, field, FieldMark::None, tooltip, cx).w(px(64.))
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
        .child(
            row()
                .gap(px(SP_1_5))
                .flex_shrink_0()
                .child(
                    div()
                        .text_size(px(TEXT_SM))
                        .text_color(rgb(t.text_muted))
                        .child("Range"),
                )
                .child(range_field("timeline-range-start", RangeProp::Start, "First frame", cx))
                .child(range_field("timeline-range-end", RangeProp::End, "Last frame", cx)),
        )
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
        // The view, interpolation and curves act on keys: hidden until
        // there are some.
        .when(animated, |d| {
            let curves = s.anim.dock.curves;
            d.child(
                segmented(t)
                    .child(
                        segment(t, "timeline-view-keys", !curves, H_XS + 2.)
                            .child("Dope sheet")
                            .tooltip(tip_detail(
                                t,
                                "Dope sheet",
                                "Every channel's keys in rows",
                                None,
                            ))
                            .on_click(cx.listener(|s, _, _, cx| {
                                cx.stop_propagation();
                                s.anim.dock.curves = false;
                                cx.notify();
                            })),
                    )
                    .child(
                        segment(t, "timeline-view-curves", curves, H_XS + 2.)
                            .child("Curves")
                            .tooltip(tip_detail(
                                t,
                                "Curves",
                                "The picked channel and its siblings on the same ruler · drag keys and Bezier handles",
                                None,
                            ))
                            .on_click(cx.listener(|s, _, _, cx| {
                                cx.stop_propagation();
                                s.anim.dock.curves = true;
                                cx.notify();
                            })),
                    ),
            )
        })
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
    // Rows past the strip: a thumb on the list's right edge shows where the
    // visible ones sit, and the wheel scrolls.
    let total = rows.len();
    let scroll_thumb = (total > VISIBLE_ROWS).then(|| {
        let track = VISIBLE_ROWS as f32 * ROW;
        let height = (track * VISIBLE_ROWS as f32 / total as f32).max(18.);
        let room = total - VISIBLE_ROWS;
        let top = RULER_H + (track - height) * dock.scroll.min(room) as f32 / room as f32;
        div()
            .absolute()
            .right(px(2.))
            .top(px(top + 2.))
            .w(px(3.))
            .h(px(height - 4.))
            .rounded_full()
            .bg(rgb(t.border_strong))
    });
    col()
        .relative()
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
        .children(scroll_thumb)
}

fn track(s: &Studio, t: Colors, rows: &[RowKind], cx: &mut Context<Studio>) -> impl IntoElement {
    let dock = &s.anim.dock;
    let timing = dock.timing(&s.scene.animation);
    let selected = s.selected_ids();
    let lanes = if dock.curves && !rows.is_empty() {
        Lanes::Curves(curve_paint(s, t, timing))
    } else {
        Lanes::Keys(
            rows.iter()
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
                .collect(),
        )
    };
    let empty = rows.is_empty();
    let marquee = match &dock.drag {
        Some(DockDrag::Marquee { start, current, .. }) => Some((*start, *current)),
        _ => None,
    };
    let delta = match &dock.drag {
        Some(DockDrag::Keys { delta, .. }) if *delta != 0 => Some(*delta),
        Some(DockDrag::CurveKeys { frames, .. }) if *frames != 0 => Some(*frames),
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
                    paint_track(window, cx, bounds, t, timing, &lanes, marquee, delta);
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

/// The curves of the active channel's group, for painting.
fn curve_paint(s: &Studio, t: Colors, timing: Timing) -> Option<CurvePaint> {
    let dock = &s.anim.dock;
    let (object, active) = active_channel(&s.scene, dock, s.selected)?;
    let paths = shown_paths(&s.scene, object, &active);
    let curves: Vec<(FCurve, u32)> = paths
        .iter()
        .filter_map(|path| {
            let curve = s.scene.animation.curve(object, path)?.clone();
            let color = component_stem(path).map_or(t.accent, |(_, index)| t.axis[index.min(2)]);
            Some((curve, color))
        })
        .collect();
    let (active_curve, _) = curves.last()?;
    let selected = active_curve
        .keys
        .iter()
        .map(|key| {
            dock.selection
                .contains(&KeyRef::new(object, &active, key.frame))
        })
        .collect();
    let range = dock.range_lock.unwrap_or_else(|| {
        let refs: Vec<&FCurve> = curves.iter().map(|(curve, _)| curve).collect();
        value_range(&refs, timing.lo, timing.hi)
    });
    Some(CurvePaint {
        curves,
        selected,
        range,
    })
}

/// A selected key: larger, in the accent, on a soft accent halo.
fn paint_selected_key(window: &mut Window, x: f32, y: f32, size: f32, shape: Shape, t: Colors) {
    paint_key(
        window,
        x,
        y,
        size + 5.,
        shape,
        tint(t.accent, 0.3),
        tint(t.accent, 0.),
    );
    paint_key(window, x, y, size, shape, hex(t.accent), hex(t.on_accent));
}

#[allow(clippy::too_many_arguments)]
fn paint_track(
    window: &mut Window,
    cx: &mut App,
    bounds: Bounds<Pixels>,
    t: Colors,
    timing: Timing,
    lanes: &Lanes,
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
    if let Lanes::Curves(_) = lanes {
        window.paint_quad(fill(
            rect(left, rows_top, width, bottom - rows_top),
            tint(t.sunken, 0.7),
        ));
    }
    if range_left > left {
        window.paint_quad(fill(rect(left, top, range_left - left, height), shade));
    }
    if range_right < left + width {
        window.paint_quad(fill(
            rect(range_right, top, left + width - range_right, height),
            shade,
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
    let values = match lanes {
        Lanes::Keys(rows) => {
            paint_rows(window, bounds, t, &map, rows);
            None
        }
        Lanes::Curves(Some(curves)) => Some(paint_curves(window, bounds, t, &map, curves)),
        Lanes::Curves(None) => None,
    };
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
    // The playback range's first and last frames label its grips, so the
    // ruler reads the same range as the header.
    let (start_x, end_x) = (map.x(start), map.x(end));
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
        let clear = (x - start_x).abs() > 22. && (x - end_x).abs() > 22.;
        if major && clear {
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
    for frame in [start, end] {
        let x = map.x(frame);
        let label = format!("{frame:.0}");
        let w = label.len() as f32 * 7. + 10.;
        window.paint_quad(
            fill(
                rect(x - w * 0.5, top + 3., w, 15.),
                tint(t.border_strong, 0.55),
            )
            .corner_radii(px(R_XS + 1.)),
        );
        paint_text(
            window,
            cx,
            &label,
            x + 0.5,
            top + 4.,
            TEXT_SM,
            hex(t.text),
            Align::Center,
        );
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
    for x in [start_x, end_x] {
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
    // Over the playhead: the value labels and the active curve's value at
    // the playhead, so the line never cuts them.
    if let (Lanes::Curves(Some(curves)), Some(values)) = (lanes, values) {
        paint_value_labels(window, cx, bounds, t, &values);
        if let Some((curve, color)) = curves.curves.last() {
            let value = curve.evaluate(timing.frame);
            let y = values.y(value);
            window.paint_quad(
                fill(rect(x - 3.5, y - 3.5, 7., 7.), hex(*color))
                    .corner_radii(px(3.5))
                    .border_widths(px(1.5))
                    .border_color(hex(ink)),
            );
            let text = short_number(value);
            let w = text.chars().count() as f32 * 6.5 + 10.;
            let tag_x = if x + 10. + w > left + width {
                x - 10. - w
            } else {
                x + 10.
            };
            window.paint_quad(
                fill(rect(tag_x, y - 9., w, 18.), hex(t.raised))
                    .corner_radii(px(R_XS + 1.))
                    .border_widths(px(1.))
                    .border_color(hex(t.border)),
            );
            paint_text(
                window,
                cx,
                &text,
                tag_x + w * 0.5,
                y - 8.,
                TEXT_SM,
                hex(t.text),
                Align::Center,
            );
        }
    }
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

/// The dope sheet's rows: their bands and keys.
fn paint_rows(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    t: Colors,
    map: &Map,
    rows: &[RowPaint],
) {
    let left = f32::from(bounds.left());
    let width = f32::from(bounds.size.width);
    let rows_top = f32::from(bounds.top()) + RULER_H;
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
    // Keys. Rows carry only keys and holds; the curve view draws motion.
    // Unselected keys are a quiet grey so the selection reads at a glance.
    for (index, row) in rows.iter().enumerate() {
        let y = rows_top + index as f32 * ROW;
        let mid = y + ROW * 0.5;
        let size = if row.kind <= 1 { 10. } else { 9. };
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
            if mark.selected {
                paint_selected_key(window, x, mid, size + 2., mark.shape, t);
            } else {
                paint_key(
                    window,
                    x,
                    mid,
                    size,
                    mark.shape,
                    hex(t.text_faint),
                    hex(t.surface),
                );
            }
        }
    }
}

/// The curve view under the ruler: value grid, the group's curves, and the
/// active curve's keys and Bezier handles. Returns its value mapping.
fn paint_curves(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    t: Colors,
    map: &Map,
    paint: &CurvePaint,
) -> ValueMap {
    let values = ValueMap::new(bounds, paint.range);
    let left = f32::from(bounds.left());
    let width = f32::from(bounds.size.width);
    let rows_top = f32::from(bounds.top()) + RULER_H;
    let bottom = f32::from(bounds.bottom());
    let per_unit = values.height / (values.hi - values.lo);
    let step = value_step(per_unit, 26.);
    let mut value = (values.lo / step).ceil() * step;
    while value <= values.hi {
        let y = values.y(value).round();
        if y > rows_top && y < bottom {
            let zero = value.abs() < step * 0.01;
            window.paint_quad(fill(
                rect(left, y, width, 1.),
                tint(if zero { t.border_strong } else { t.hairline }, 0.8),
            ));
        }
        value += step;
    }
    let count = paint.curves.len();
    for (index, (curve, color)) in paint.curves.iter().enumerate() {
        let active = index + 1 == count;
        let points: Vec<(f32, f32)> = (0..=((width / 2.) as usize))
            .map(|i| {
                let x = left + i as f32 * 2.;
                (x, values.y(curve.evaluate(map.frame(x))))
            })
            .collect();
        if active {
            polyline(window, &points, hex(*color), 2.);
        } else {
            polyline(window, &points, tint(*color, 0.4), 1.25);
            for key in &curve.keys {
                paint_key(
                    window,
                    map.x(key.frame),
                    values.y(key.value),
                    6.,
                    Shape::Diamond,
                    tint(*color, 0.6),
                    hex(t.sunken),
                );
            }
        }
    }
    let Some((curve, _)) = paint.curves.last() else {
        return values;
    };
    // Handles of the active curve, brighter on selected keys.
    for (index, right) in live_handles(curve) {
        let key = &curve.keys[index];
        let on = paint.selected.get(index).copied().unwrap_or(false);
        let handle = if right { key.right } else { key.left };
        let k = (map.x(key.frame), values.y(key.value));
        let h = (map.x(handle.frame), values.y(handle.value));
        polyline(
            window,
            &[k, h],
            tint(
                if on { t.text } else { t.text_faint },
                if on { 0.8 } else { 0.55 },
            ),
            1.,
        );
        let r = if on { 3.5 } else { 3. };
        window.paint_quad(
            fill(
                rect(h.0 - r, h.1 - r, r * 2., r * 2.),
                hex(if on { t.text } else { t.sunken }),
            )
            .corner_radii(px(r))
            .border_widths(px(1.25))
            .border_color(hex(if on { t.sunken } else { t.text_muted })),
        );
    }
    for (key, on) in curve.keys.iter().zip(&paint.selected) {
        let (x, y) = (map.x(key.frame), values.y(key.value));
        let shape = shape_of(key.interpolation);
        if *on {
            paint_selected_key(window, x, y, 10., shape, t);
        } else {
            paint_key(window, x, y, 9., shape, hex(t.text_muted), hex(t.sunken));
        }
    }
    values
}

/// Value labels at the curve view's left edge, on a backing so the grid
/// and playhead never cut them.
fn paint_value_labels(
    window: &mut Window,
    cx: &mut App,
    bounds: Bounds<Pixels>,
    t: Colors,
    values: &ValueMap,
) {
    let left = f32::from(bounds.left());
    let rows_top = f32::from(bounds.top()) + RULER_H;
    let bottom = f32::from(bounds.bottom());
    let step = value_step(values.height / (values.hi - values.lo), 26.);
    let mut value = (values.lo / step).ceil() * step;
    while value <= values.hi {
        let y = values.y(value).round();
        if y - 8. > rows_top && y + 8. < bottom {
            let text = grid_number(value, step);
            let w = text.chars().count() as f32 * 6. + 8.;
            window.paint_quad(
                fill(rect(left + 3., y - 8., w, 16.), tint(t.surface, 0.92)).corner_radii(px(R_XS)),
            );
            paint_text(
                window,
                cx,
                &text,
                left + 3. + w * 0.5,
                y - 7.,
                TEXT_XS,
                hex(t.text_faint),
                Align::Center,
            );
        }
        value += step;
    }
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
        // (after the close button).
        .right(px(SP_2 + H_SM + SP_2))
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

/// How a key toggle's diamond draws.
#[derive(Clone, Copy, PartialEq)]
enum Fill {
    Hollow,
    Half,
    Full,
}

/// Key state of an animatable inspector field, as a wash on the well: soft
/// accent when animated, a stronger accent with an accent edge on a key at
/// this frame, amber when edited and not keyed. The key toggle sits outside
/// the fields ([`key_toggle`]). Also records where the field is, for `I`.
pub(crate) fn decorate_field(
    field: Stateful<Div>,
    t: Colors,
    s: &Studio,
    f: Field,
    active: bool,
) -> Stateful<Div> {
    let fields = s.anim.fields.clone();
    let field = field.child(
        canvas(
            move |bounds, window, _| {
                // Only what shows: a field scrolled out of the inspector may
                // lie under the strip.
                let shown = bounds.intersect(&window.content_mask().bounds);
                fields.borrow_mut().push((f, shown));
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
        .size_full(),
    );
    if active {
        return field;
    }
    match s.field_key_state(f) {
        Some(KeyState::Animated) => field.bg(rgb(mix(t.field, t.accent, 0.14))),
        Some(KeyState::Keyed) => field
            .bg(rgb(mix(t.field, t.accent, 0.3)))
            .border_color(rgb(t.accent_border)),
        Some(KeyState::Changed) => field
            .bg(rgb(mix(t.field, t.warning, 0.24)))
            .border_color(rgb(mix(t.field, t.warning, 0.6))),
        None => field,
    }
}

/// Width of the key toggle after an inspector row.
const KEY_TOGGLE_W: f32 = 18.;

/// The key toggle after an animatable inspector row, outside its fields as
/// in Blender: a hollow diamond when the value can be keyed, half filled
/// when it is animated, filled on a key at this frame, amber when edited
/// and not keyed. A click keys the row at the playhead, or removes the key
/// on this frame. Rows of an object with no animation show nothing.
pub(crate) fn key_toggle(
    t: Colors,
    s: &Studio,
    f: Field,
    cx: &mut Context<Studio>,
) -> Option<AnyElement> {
    let id = s.selected?;
    s.scene.animation.action(id)?;
    crate::anim::field_group(f)?;
    if !s.field_keyable(f) {
        // Keeps the row's fields in line with its keyable neighbours'.
        return Some(div().w(px(KEY_TOGGLE_W)).flex_shrink_0().into_any_element());
    }
    let state = s.field_key_state(f);
    let frame = short_number(s.scene.animation.frame);
    let (ink, shape, title, detail) = match state {
        Some(KeyState::Keyed) => (
            t.accent,
            Fill::Full,
            "Delete key",
            format!("Remove the key on frame {frame}"),
        ),
        Some(KeyState::Changed) => (
            t.warning,
            Fill::Full,
            "Key the change",
            format!(
                "Keep this edit as a key on frame {frame}; otherwise it is lost when the frame changes"
            ),
        ),
        Some(KeyState::Animated) => (
            t.accent,
            Fill::Half,
            "Insert key",
            format!("Animated · key the value on frame {frame}"),
        ),
        None => (
            t.text_faint,
            Fill::Hollow,
            "Insert key",
            format!("Key the value on frame {frame}"),
        ),
    };
    let edge = t.surface;
    Some(
        div()
            .id(SharedString::from(format!("key-toggle-{f:?}")))
            .w(px(KEY_TOGGLE_W))
            .h(px(H_SM))
            .flex_shrink_0()
            .rounded(px(R_SM))
            .cursor_pointer()
            .hover(move |d| d.bg(rgb(t.control_hover)))
            .tooltip(tip_detail(t, title, detail, Some("I")))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |s, _, _, cx| {
                cx.stop_propagation();
                s.toggle_field_key(f, cx);
            }))
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let x = f32::from(bounds.left()) + f32::from(bounds.size.width) * 0.5;
                        let y = f32::from(bounds.top()) + f32::from(bounds.size.height) * 0.5;
                        const SIZE: f32 = 10.;
                        paint_key(window, x, y, SIZE, Shape::Diamond, hex(ink), hex(edge));
                        if shape == Fill::Full {
                            return;
                        }
                        paint_key(
                            window,
                            x,
                            y,
                            SIZE - 3.6,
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
                .size_full(),
            )
            .into_any_element(),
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
        let timing = self.anim.dock.timing(&self.scene.animation);
        (Map::new(bounds, timing), bounds)
    }

    /// Show the keys of `edited` while a drag shapes them. The playhead and
    /// the range stay live, so an animation that is playing plays on.
    fn show_dragged_keys(&mut self, mut edited: Animation, cx: &mut Context<Self>) {
        std::mem::swap(&mut self.scene.animation.actions, &mut edited.actions);
        self.reevaluate(&edited, cx);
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
                // The value being typed belongs to what is selected now.
                if !self.settle_field(cx) {
                    return;
                }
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
        // The value being typed belongs to the frame shown now.
        if !self.settle_field(cx) {
            return;
        }
        self.end_live_tool(cx);
        self.anim.dock.menu = false;
        let (map, bounds) = self.track_map();
        let (x, y) = (f32::from(event.position.x), f32::from(event.position.y));
        let animation = &self.scene.animation;
        if y < f32::from(bounds.top()) + RULER_H {
            let near_foot = y > f32::from(bounds.top()) + RULER_H - 12.;
            let start = map.x(animation.frame_start as f32);
            let end = map.x(animation.frame_end as f32);
            if near_foot && ((x - start).abs() < 6. || (x - end).abs() < 6.) {
                self.anim.dock.span_lock = Some((map.lo, map.hi));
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
        if self.anim.dock.curves && !dock_rows(&self.scene, &self.anim.dock).is_empty() {
            self.curve_mouse_down(event);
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
            dock.span_lock = Some((map.lo, map.hi));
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

    /// The curve view as painted: its object, the channels it draws (the
    /// active one last) and its frame and value mappings.
    fn curve_layout(&self) -> Option<(u64, Vec<String>, Map, ValueMap)> {
        let dock = &self.anim.dock;
        let (object, active) = active_channel(&self.scene, dock, self.selected)?;
        let paths = shown_paths(&self.scene, object, &active);
        let (map, bounds) = self.track_map();
        let range = dock.range_lock.unwrap_or_else(|| {
            let curves: Vec<&FCurve> = paths
                .iter()
                .filter_map(|path| self.scene.animation.curve(object, path))
                .collect();
            value_range(&curves, map.lo, map.hi)
        });
        Some((object, paths, map, ValueMap::new(bounds, range)))
    }

    /// Press in the curve view: grab the nearest handle of the active curve
    /// or key of a drawn curve, else start a marquee.
    fn curve_mouse_down(&mut self, event: &MouseDownEvent) {
        let marquee = DockDrag::Marquee {
            start: event.position,
            current: event.position,
            additive: event.modifiers.shift,
        };
        let Some((object, paths, map, values)) = self.curve_layout() else {
            self.anim.dock.drag = Some(marquee);
            return;
        };
        let (x, y) = (f32::from(event.position.x), f32::from(event.position.y));
        let distance = |frame: f32, value: f32| (map.x(frame) - x).hypot(values.y(value) - y);
        let animation = &self.scene.animation;
        let Some(active) = paths.last().cloned() else {
            self.anim.dock.drag = Some(marquee);
            return;
        };
        // The nearest handle of the active curve, and the nearest key of any
        // drawn curve (the active one wins ties).
        let handle = animation.curve(object, &active).and_then(|curve| {
            live_handles(curve)
                .into_iter()
                .map(|(index, right)| {
                    let key = &curve.keys[index];
                    let h = if right { key.right } else { key.left };
                    (index, right, key.frame, distance(h.frame, h.value))
                })
                .filter(|hit| hit.3 <= HANDLE_HIT)
                .min_by(|a, b| a.3.total_cmp(&b.3))
        });
        let key = paths
            .iter()
            .rev()
            .filter_map(|path| {
                let curve = animation.curve(object, path)?;
                curve
                    .keys
                    .iter()
                    .map(|key| (path.clone(), key.frame, distance(key.frame, key.value)))
                    .filter(|hit| hit.2 <= KEY_HIT)
                    .min_by(|a, b| a.2.total_cmp(&b.2))
            })
            .min_by(|a, b| a.2.total_cmp(&b.2));
        let range = Some((values.lo, values.hi));
        let before = Box::new(self.scene.clone());
        let dock = &mut self.anim.dock;
        match (handle, key) {
            (Some((index, right, frame, d)), key) if key.as_ref().is_none_or(|k| d < k.2) => {
                dock.selection = [KeyRef::new(object, &active, frame)].into_iter().collect();
                dock.range_lock = range;
                dock.drag = Some(DockDrag::Handle {
                    object,
                    path: active,
                    key: index,
                    right,
                    before,
                });
                self.status = "Drag the handle to shape the curve · the pair stays aligned".into();
            }
            (_, Some((path, frame, _))) => {
                let hit = KeyRef::new(object, &path, frame);
                if event.modifiers.shift {
                    if !dock.selection.remove(&hit) {
                        dock.selection.insert(hit);
                    }
                } else if !dock.selection.contains(&hit) {
                    dock.selection = [hit].into_iter().collect();
                }
                dock.channel = Some((object, path.clone()));
                let keys: BTreeSet<KeyRef> = dock
                    .selection
                    .iter()
                    .filter(|key| key.object == object && paths.contains(&key.path))
                    .cloned()
                    .collect();
                dock.range_lock = range;
                dock.span_lock = Some((map.lo, map.hi));
                dock.drag = Some(DockDrag::CurveKeys {
                    origin: event.position,
                    keys,
                    frames: 0,
                    value: 0.,
                    before,
                });
                self.status = format!(
                    "{} at frame {} · drag to move in time and value",
                    channel_label(&path),
                    short_number(frame)
                );
            }
            _ => dock.drag = Some(marquee),
        }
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
        let values = self
            .anim
            .dock
            .range_lock
            .map(|range| ValueMap::new(track, range));
        let Some(drag) = self.anim.dock.drag.as_mut() else {
            return;
        };
        let x = f32::from(event.position.x);
        let y = f32::from(event.position.y);
        match drag {
            DockDrag::Handle {
                object,
                path,
                key,
                right,
                before,
            } => {
                let Some(values) = values else {
                    return;
                };
                let mut animation = before.animation.clone();
                if let Some(curve) = animation
                    .action_mut(*object)
                    .and_then(|action| action.curve_mut(path))
                {
                    drag_handle(curve, *key, *right, map.frame(x), values.value(y));
                }
                self.show_dragged_keys(animation, cx);
            }
            DockDrag::CurveKeys {
                origin,
                keys,
                frames,
                value,
                before,
            } => {
                let Some(values) = values else {
                    return;
                };
                let moved = ((x - f32::from(origin.x)) / map.per_frame()).round() as i32;
                let moved = shift_in_bounds(keys, moved);
                let lift = values.value(y) - values.value(f32::from(origin.y));
                if moved == *frames && (lift - *value).abs() < 1.0e-6 {
                    return;
                }
                *frames = moved;
                *value = lift;
                let mut animation = before.animation.clone();
                move_keys(&mut animation, keys, moved as f32, lift);
                self.show_dragged_keys(animation, cx);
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
                let frame = map.frame(x).round();
                let frame = frame.clamp(-animation::MAX_FRAME, animation::MAX_FRAME) as i32;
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
                let moved = shift_in_bounds(&self.anim.dock.selection, moved);
                if moved == *delta {
                    return;
                }
                *delta = moved;
                let mut animation = before.animation.clone();
                move_keys(&mut animation, &self.anim.dock.selection, moved as f32, 0.);
                self.show_dragged_keys(animation, cx);
            }
        }
        cx.stop_propagation();
    }

    fn dock_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.finish_dock_drag(cx);
    }

    /// End the drag in the timeline where it is, as one undo step.
    pub(crate) fn finish_dock_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.anim.dock.drag.take() else {
            return;
        };
        self.anim.dock.range_lock = None;
        self.anim.dock.span_lock = None;
        // Compared below without the playhead, which playback moves on.
        let range = |animation: &Animation| (animation.frame_start, animation.frame_end);
        match drag {
            DockDrag::Scrub => {}
            DockDrag::Handle {
                object,
                path,
                key,
                before,
                ..
            } => {
                if before.animation.actions != self.scene.animation.actions {
                    self.history.checkpoint(&before);
                    self.mark_edited();
                    let kind = self
                        .scene
                        .animation
                        .curve(object, &path)
                        .and_then(|curve| curve.keys.get(key))
                        .map_or(HandleType::Aligned, |key| key.right.kind);
                    self.status = format!(
                        "Shaped {} · handles {}",
                        channel_label(&path),
                        kind.label().to_lowercase()
                    );
                }
            }
            DockDrag::CurveKeys {
                keys,
                frames,
                value,
                before,
                ..
            } => {
                if before.animation.actions != self.scene.animation.actions {
                    self.history.checkpoint(&before);
                    self.mark_edited();
                    let shift = i64::from(frames) * 1000;
                    self.anim.dock.selection = std::mem::take(&mut self.anim.dock.selection)
                        .into_iter()
                        .map(|key| {
                            if keys.contains(&key) {
                                KeyRef {
                                    frame: key.frame + shift,
                                    ..key
                                }
                            } else {
                                key
                            }
                        })
                        .collect();
                    let mut moves = Vec::new();
                    if frames != 0 {
                        moves.push(format!(
                            "{frames} frame{}",
                            if frames.abs() == 1 { "" } else { "s" }
                        ));
                    }
                    if value.abs() > 1.0e-6 {
                        moves.push(format!("{} in value", short_number(value)));
                    }
                    self.status = format!(
                        "Moved {} key{} by {}",
                        keys.len(),
                        if keys.len() == 1 { "" } else { "s" },
                        moves.join(" and ")
                    );
                }
            }
            DockDrag::Range { before, .. } => {
                if range(&before.animation) != range(&self.scene.animation) {
                    self.history.checkpoint(&before);
                    self.mark_edited();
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
                    self.mark_edited();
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
                if (x1 - x0 > 2. || y1 - y0 > 2.)
                    && self.anim.dock.curves
                    && let Some((object, paths, map, values)) = self.curve_layout()
                {
                    let mut picked = Vec::new();
                    for path in &paths {
                        let Some(curve) = self.scene.animation.curve(object, path) else {
                            continue;
                        };
                        for key in &curve.keys {
                            let (x, y) = (map.x(key.frame), values.y(key.value));
                            if x >= x0 && x <= x1 && y >= y0 && y <= y1 {
                                picked.push(KeyRef::new(object, path, key.frame));
                            }
                        }
                    }
                    self.anim.dock.selection.extend(picked);
                } else if x1 - x0 > 2. || y1 - y0 > 2. {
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
        self.end_live_tool(cx);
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
            self.mark_edited();
        }
        self.status = format!(
            "Deleted {removed} key{}",
            if removed == 1 { "" } else { "s" }
        );
        self.reevaluate(&before.animation, cx);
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
        self.end_live_tool(cx);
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
                .paste(at, key);
            pasted.insert(KeyRef::new(object, &path, at));
        }
        if pasted.is_empty() {
            self.status = "Those channels do not exist on the selection".into();
            cx.notify();
            return;
        }
        self.history.checkpoint(&before);
        self.mark_edited();
        self.status = format!(
            "Pasted {} key{} at frame {frame}",
            pasted.len(),
            if pasted.len() == 1 { "" } else { "s" }
        );
        self.anim.dock.selection = pasted;
        self.reevaluate(&before.animation, cx);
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

/// Where frames and keys draw, for tests to point at.
#[cfg(test)]
impl Studio {
    /// The middle of dope sheet row `row` (0 is All keys) at `frame`.
    pub(crate) fn dock_point(&self, frame: f32, row: usize) -> Point<Pixels> {
        let (map, bounds) = self.track_map();
        point(
            px(map.x(frame)),
            bounds.top() + px(RULER_H + ROW * (row as f32 + 0.5)),
        )
    }

    /// The key of channel `path` at `frame` in the curve view.
    pub(crate) fn curve_point(&self, path: &str, frame: f32) -> Option<Point<Pixels>> {
        let (object, _, map, values) = self.curve_layout()?;
        let curve = self.scene.animation.curve(object, path)?;
        let key = curve.keys[curve.key_at(frame)?];
        Some(point(px(map.x(key.frame)), px(values.y(key.value))))
    }
}

/// As much of a move of the `selection`'s keys by `frames` as keeps every one
/// within the frame limits. A project with a key past them cannot be saved.
fn shift_in_bounds(selection: &BTreeSet<KeyRef>, frames: i32) -> i32 {
    let limit = frame_id(animation::MAX_FRAME);
    let first = selection.iter().map(|key| key.frame).min().unwrap_or(0);
    let last = selection.iter().map(|key| key.frame).max().unwrap_or(0);
    let (lowest, highest) = (-(limit + first) / 1000, (limit - last) / 1000);
    i64::from(frames).max(lowest).min(highest) as i32
}

/// Move the `selection`'s keys by `delta` frames and `value`. A moved key
/// replaces an unselected key it lands on.
fn move_keys(animation: &mut Animation, selection: &BTreeSet<KeyRef>, delta: f32, value: f32) {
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
                    key.value += value;
                    key.left.value += value;
                    key.right.value += value;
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

/// What a test takes hold of to start each drag that edits the animation.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Grip {
    KeyRow,
    CurveKey,
    CurveHandle,
    RangeEnd,
}

#[cfg(test)]
impl Studio {
    /// Where the strip, as last painted, shows `grip` of the active
    /// channel's first key.
    pub(crate) fn grip_position(&self, grip: Grip) -> Point<Pixels> {
        let (object, paths, map, values) = self.curve_layout().unwrap();
        let top = f32::from(self.anim.dock.track.get().top());
        let animation = &self.scene.animation;
        let key = animation.curve(object, paths.last().unwrap()).unwrap().keys[0];
        let (x, y) = match grip {
            Grip::KeyRow => (map.x(key.frame), top + RULER_H + ROW * 0.5),
            Grip::CurveKey => (map.x(key.frame), values.y(key.value)),
            Grip::CurveHandle => (map.x(key.right.frame), values.y(key.right.value)),
            Grip::RangeEnd => (map.x(animation.frame_end as f32), top + RULER_H - 6.),
        };
        point(px(x), px(y))
    }
}

#[cfg(test)]
mod tests {
    // Not a glob import: `gpui::*` brings its own `test` attribute.
    use super::{
        KeyRef, Map, NAMES_W, ROW, RULER_H, RowKind, TimelineDockState, dock_rows, drag_handle,
        frame_id, grid_number, live_handles, move_keys, row_curves, row_keys_at, row_marks,
        shift_in_bounds, shown_paths, tick_step, value_range, value_step,
    };
    use crate::app::Field;
    use crate::testing::TestStudio;
    use glam::Vec2;
    use gpui::{Bounds, point, px, size};
    use std::collections::BTreeSet;
    use supersolid_core::animation::{self, HandleType, Interpolation, KeyOptions};
    use supersolid_core::{Primitive, Scene};

    /// A row selects another object and the ruler shows another frame. What
    /// was being typed belongs to the ones shown before the press.
    #[test]
    fn a_typed_value_is_applied_before_the_timeline_moves_on() {
        const Y: &str = "transform.translation.y";
        let mut scene = Scene::empty();
        let [a, b] = [(); 2].map(|()| scene.add(Primitive::Cube));
        for id in [a, b] {
            for frame in [1., 48.] {
                animation::insert_key(&mut scene, id, Y, frame, 1., KeyOptions::default()).unwrap();
            }
        }
        let mut test = TestStudio::open(scene);
        let type_height = |test: &mut TestStudio, text: &str| {
            test.update(|s, w, cx| {
                s.select_objects([a].into(), Some(a));
                s.begin_field(Field::Translation(1), w, cx);
            });
            test.keys(text);
        };
        let heights = |test: &mut TestStudio| {
            test.update(|s, _, _| {
                [a, b].map(|id| s.scene.object(id).unwrap().transform.translation.y)
            })
        };
        test.update(|s, _, cx| s.go_to_frame(11., cx));
        let (row, ruler) = test.update(|s, _, _| {
            let index = dock_rows(&s.scene, &s.anim.dock)
                .iter()
                .position(|row| *row == RowKind::Object(b))
                .unwrap();
            let (map, track) = s.track_map();
            let (left, top) = (f32::from(track.left()), f32::from(track.top()));
            let row = Vec2::new(
                left - NAMES_W * 0.5,
                top + RULER_H + ROW * (index as f32 + 0.5),
            );
            (row, Vec2::new(map.x(20.), top + 4.))
        });

        type_height(&mut test, "5");
        test.click(row);
        test.update(|s, _, _| assert_eq!(s.selected, Some(b), "the row was clicked"));
        assert_eq!(heights(&mut test), [5., 1.]);

        test.update(|s, _, _| s.anim.autokey = true);
        type_height(&mut test, "7");
        test.click(ruler);
        test.update(|s, _, _| {
            assert_eq!(s.scene.animation.frame, 20., "the ruler was pressed");
            assert!(s.active_field.is_none());
            let curve = s.scene.animation.curve(a, Y).unwrap();
            assert_eq!(
                curve.key_at(11.).map(|index| curve.keys[index].value),
                Some(7.)
            );
            assert!(curve.key_at(20.).is_none());
        });
    }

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
        move_keys(&mut scene.animation, &selection, 23., 0.);
        let curve = scene
            .animation
            .curve(id, "transform.translation.x")
            .unwrap();
        let frames: Vec<f32> = curve.keys.iter().map(|k| k.frame).collect();
        assert_eq!(frames, [24., 48.]);
        assert_eq!(curve.keys[0].value, 0.);
    }

    /// Location Y of the capture: up to a peak at 24 and back.
    fn hump() -> animation::FCurve {
        let mut curve = animation::FCurve::new("transform.translation.y");
        for (frame, value) in [(1., 0.59), (24., 1.85), (48., 0.59)] {
            curve.insert(frame, value, None);
        }
        curve
    }

    #[test]
    fn dragging_an_auto_handle_aligns_the_pair() {
        let mut curve = hump();
        let peak = curve.keys[1];
        // Auto clamped at the peak: flat both ways.
        assert_eq!(peak.right.kind, HandleType::AutoClamped);
        assert!((peak.right.value - peak.value).abs() < 1e-5);
        let left_length = (peak.left.frame - peak.frame).hypot(peak.left.value - peak.value);
        let before = curve.evaluate(28.);
        assert!(drag_handle(&mut curve, 1, true, 31., 2.15));
        let key = curve.keys[1];
        assert_eq!(key.left.kind, HandleType::Aligned);
        assert_eq!(key.right.kind, HandleType::Aligned);
        // The dragged handle is where the pointer put it.
        assert!((key.right.frame - 31.).abs() < 1e-4);
        assert!((key.right.value - 2.15).abs() < 1e-4);
        // Its partner turned to stay in line through the key, opposite and
        // as long as it was.
        let out = (key.right.frame - key.frame, key.right.value - key.value);
        let back = (key.left.frame - key.frame, key.left.value - key.value);
        assert!((out.0 * back.1 - out.1 * back.0).abs() < 1e-3);
        assert!(out.0 * back.0 < 0.);
        assert!((back.0.hypot(back.1) - left_length).abs() < 1e-3);
        // The curve now rises past the key before it falls.
        assert!(curve.evaluate(28.) > before);
        assert!(curve.evaluate(26.) > key.value);
        // Other keys keep their automatic handles.
        assert_eq!(curve.keys[0].right.kind, HandleType::AutoClamped);
    }

    #[test]
    fn handles_stay_on_their_side_and_free_ones_move_alone() {
        let mut curve = hump();
        drag_handle(&mut curve, 1, true, 10., 1.85);
        assert!(curve.keys[1].right.frame >= curve.keys[1].frame);
        let mut curve = hump();
        curve.keys[1].set_handles(HandleType::Free);
        curve.recalc_handles();
        let left = curve.keys[1].left;
        drag_handle(&mut curve, 1, false, 20., 1.2);
        let key = curve.keys[1];
        assert_eq!(key.left.kind, HandleType::Free);
        assert!((key.left.frame - 20.).abs() < 1e-4 && (key.left.value - 1.2).abs() < 1e-4);
        assert_ne!(key.left, left);
        assert!((key.right.value - 1.85).abs() < 1e-4);
        // A vector handle becomes free when moved; the other side keeps its type.
        let mut curve = hump();
        curve.keys[1].set_handles(HandleType::Vector);
        curve.recalc_handles();
        drag_handle(&mut curve, 1, true, 30., 2.);
        assert_eq!(curve.keys[1].right.kind, HandleType::Free);
        assert_eq!(curve.keys[1].left.kind, HandleType::Vector);
        assert!(!drag_handle(&mut curve, 7, true, 30., 2.));
    }

    #[test]
    fn only_handles_of_bezier_segments_show() {
        let mut curve = hump();
        assert_eq!(
            live_handles(&curve),
            [(0, true), (1, false), (1, true), (2, false)]
        );
        curve.keys[1].interpolation = Interpolation::Linear;
        assert_eq!(live_handles(&curve), [(0, true), (1, false)]);
    }

    #[test]
    fn the_curve_view_spans_values_and_handles() {
        let mut curve = hump();
        let (lo, hi) = value_range(&[&curve], 0., 50.);
        assert!(lo < 0.59 && hi > 1.85);
        drag_handle(&mut curve, 1, true, 31., 3.5);
        let (_, hi) = value_range(&[&curve], 0., 50.);
        assert!(hi > 3.5, "the dragged handle stays in view");
        // A flat curve still gets a band around its value.
        let flat = animation::FCurve::new("visible");
        let (lo, hi) = value_range(&[&flat], 0., 10.);
        assert!(lo < -0.4 && hi > 0.4);
        assert_eq!(value_step(50., 26.), 1.);
        assert_eq!(value_step(20., 26.), 2.);
        assert_eq!(value_step(400., 26.), 0.1);
        assert_eq!(grid_number(-2., 1.), "\u{2212}2");
        assert_eq!(grid_number(0.5, 0.5), "0.5");
        assert_eq!(grid_number(0.3, 0.1), "0.3");
        assert_eq!(grid_number(0.25, 0.05), "0.25");
    }

    #[test]
    fn curves_show_the_active_channel_with_its_siblings() {
        let (mut scene, id) = keyed();
        animation::insert_key(
            &mut scene,
            id,
            "transform.translation.y",
            1.,
            0.,
            KeyOptions::default(),
        )
        .unwrap();
        let paths = shown_paths(&scene, id, "transform.translation.y");
        assert_eq!(
            paths,
            ["transform.translation.x", "transform.translation.y"],
            "siblings first, the active channel last"
        );
        assert_eq!(shown_paths(&scene, id, "visible"), ["visible"]);
    }

    #[test]
    fn moving_curve_keys_lifts_values_and_handles() {
        let (mut scene, id) = keyed();
        let selection: BTreeSet<KeyRef> = [KeyRef::new(id, "transform.translation.x", 24.)]
            .into_iter()
            .collect();
        let before = scene
            .animation
            .curve(id, "transform.translation.x")
            .unwrap()
            .keys[1];
        move_keys(&mut scene.animation, &selection, 2., 0.5);
        let key = scene
            .animation
            .curve(id, "transform.translation.x")
            .unwrap()
            .keys[1];
        assert_eq!(key.frame, 26.);
        assert!((key.value - (before.value + 0.5)).abs() < 1e-5);
    }

    #[test]
    fn the_ruler_holds_still_while_the_range_is_dragged() {
        let (mut scene, _) = keyed();
        let mut dock = TimelineDockState::default();
        let bounds = Bounds::new(point(px(220.), px(0.)), size(px(900.), px(200.)));
        let map = Map::new(bounds, dock.timing(&scene.animation));
        dock.span_lock = Some((map.lo, map.hi));
        // Halfway back to frame 60 the pointer still reads the frame it is on.
        let (from, to) = (map.x(120.), map.x(60.));
        for step in 1..=20 {
            let x = from + (to - from) * step as f32 / 20.;
            let held = Map::new(bounds, dock.timing(&scene.animation));
            scene.animation.frame_end = held.frame(x).round() as i32;
        }
        assert_eq!(scene.animation.frame_end, 60);
        // The new range shows once the handle is let go.
        dock.span_lock = None;
        assert!(dock.timing(&scene.animation).hi < map.hi);
    }

    #[test]
    fn undone_key_moves_leave_no_other_key_picked() {
        let (mut scene, id) = keyed();
        let mut dock = TimelineDockState::default();
        let x = |frame| KeyRef::new(id, "transform.translation.x", frame);
        let z = |frame| KeyRef::new(id, "transform.rotation.z", frame);
        let before = scene.animation.clone();
        // Key 1 lands on key 24 and replaces it; undo brings both back.
        move_keys(
            &mut scene.animation,
            &[x(1.)].into_iter().collect(),
            23.,
            0.,
        );
        let picked: BTreeSet<KeyRef> = [x(24.), z(48.)].into_iter().collect();
        dock.selection = picked.clone();
        dock.forget_changed_keys(&scene.animation, &scene.animation);
        assert_eq!(dock.selection, picked);
        dock.forget_changed_keys(&scene.animation, &before);
        assert_eq!(dock.selection, [z(48.)].into_iter().collect());
        // Undoing the first keys takes the curves away as a whole.
        dock.forget_changed_keys(&before, &animation::Animation::default());
        assert!(dock.selection.is_empty());
    }

    #[test]
    fn a_move_of_keys_stops_at_the_frame_limits() {
        let keys = [(1, 24.), (2, 100.)]
            .map(|(object, frame)| KeyRef::new(object, "visible", frame))
            .into_iter()
            .collect();
        assert_eq!(shift_in_bounds(&keys, -30), -30);
        assert_eq!(shift_in_bounds(&keys, i32::MAX), 999_900);
        assert_eq!(shift_in_bounds(&keys, i32::MIN), -1_000_024);
    }

    #[test]
    fn ruler_steps_follow_zoom() {
        assert_eq!(tick_step(10., 56.), 10.);
        assert_eq!(tick_step(3., 56.), 20.);
        assert_eq!(tick_step(60., 56.), 1.);
        assert_eq!(tick_step(0.2, 56.), 500.);
    }
}
