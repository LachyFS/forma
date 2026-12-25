use crate::app::{Command, EditMode, Studio, Tool};
use glam::{Mat4, Vec2, Vec3};
use gpui::{
    AnyElement, Bounds, Context, DispatchPhase, HitboxBehavior, Modifiers, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, Point, ScrollEvent, Size,
    TextRun, Window, canvas, div, fill, point, prelude::*, px, rgb, size,
};
use std::{collections::BTreeSet, rc::Rc};
use supersolid_render::RenderMode;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WorldBounds {
    min: Vec3,
    max: Vec3,
}

impl WorldBounds {
    fn from_points(points: impl IntoIterator<Item = Vec3>) -> Option<Self> {
        let mut points = points.into_iter().filter(|point| point.is_finite());
        let first = points.next()?;
        Some(points.fold(
            Self {
                min: first,
                max: first,
            },
            |bounds, point| Self {
                min: bounds.min.min(point),
                max: bounds.max.max(point),
            },
        ))
    }

    pub(crate) fn dimensions(self) -> Vec3 {
        self.max - self.min
    }
}

#[derive(Default)]
pub(crate) struct SelectionMeasurements {
    pub(crate) bounds: Option<WorldBounds>,
    edges: Vec<[Vec3; 2]>,
    pub(crate) edge_count: usize,
    pub(crate) edge_length: f64,
}

/// The selection key changes independently from geometry. Geometry invalidation
/// clears this cache, so camera motion and progressive frames do not walk meshes.
pub(crate) struct MeasurementCache {
    objects: BTreeSet<u64>,
    components: Rc<crate::app::selection::ShownComponents>,
    mode: EditMode,
    values: Rc<SelectionMeasurements>,
}

fn measure_selection(
    scene: &supersolid_core::Scene,
    objects: &BTreeSet<u64>,
    components: &BTreeSet<supersolid_core::MeshElement>,
    mode: EditMode,
) -> SelectionMeasurements {
    let mut measurements = SelectionMeasurements::default();
    let mut object_bounds = Vec::new();
    for id in objects {
        if !scene.is_effectively_visible(*id) {
            continue;
        }
        let Some(object) = scene.mesh_instance(*id) else {
            continue;
        };
        let point = |index: u32| {
            object
                .mesh
                .positions
                .get(index as usize)
                .map(|point| object.world_transform.transform_point3(*point))
        };
        let bounds = if mode == EditMode::Object {
            WorldBounds::from_points(
                object
                    .mesh
                    .positions
                    .iter()
                    .map(|point| object.world_transform.transform_point3(*point)),
            )
        } else {
            WorldBounds::from_points(components.iter().flat_map(|element| {
                element
                    .vertex_indices(object.mesh)
                    .into_iter()
                    .filter_map(point)
            }))
        };
        if let Some(bounds) = bounds {
            object_bounds.extend([bounds.min, bounds.max]);
        }
        if mode == EditMode::Edge {
            // Canonicalize defensively so the same edge cannot count twice.
            let edges: BTreeSet<_> = components
                .iter()
                .filter_map(|element| match *element {
                    supersolid_core::MeshElement::Edge([a, b]) if a != b => {
                        Some([a.min(b), a.max(b)])
                    }
                    _ => None,
                })
                .collect();
            for [a, b] in edges {
                let (Some(a), Some(b)) = (point(a), point(b)) else {
                    continue;
                };
                let length = a.as_dvec3().distance(b.as_dvec3());
                if !length.is_finite() {
                    continue;
                }
                measurements.edge_count += 1;
                measurements.edge_length += length;
                // Keep overlay work bounded even with thousands of selected edges.
                if measurements.edges.len() < 12 {
                    measurements.edges.push([a, b]);
                }
            }
        }
    }
    measurements.bounds = WorldBounds::from_points(object_bounds);
    measurements
}

pub(crate) fn measurement_value(value: f64) -> String {
    if value == 0. {
        "0".into()
    } else if !(0.001..100_000.).contains(&value.abs()) {
        format!("{value:.3e}")
    } else {
        format!("{value:.3}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .into()
    }
}

/// The view's name for the view controls. Named orthographic views say so,
/// since Draw mode and the numpad views switch projection for the user.
pub(crate) fn camera_view_label(camera: supersolid_core::Camera) -> &'static str {
    if !camera.orthographic {
        return "User perspective";
    }
    let facing = camera.view_matrix().inverse().z_axis.truncate();
    for (axis, positive, negative) in [
        (Vec3::X, "Right · Ortho", "Left · Ortho"),
        (Vec3::Y, "Top · Ortho", "Bottom · Ortho"),
        (Vec3::Z, "Front · Ortho", "Back · Ortho"),
    ] {
        if facing.dot(axis) > 0.99999 {
            return positive;
        }
        if facing.dot(-axis) > 0.99999 {
            return negative;
        }
    }
    "User orthographic"
}

/// Top of the orientation gizmo, below the floating view controls.
const GIZMO_TOP: f32 = 56.;
const GIZMO_RIGHT: f32 = 12.;
const GIZMO_SIZE: f32 = 108.;
/// Distance from the gizmo's centre to an axis handle facing sideways.
const GIZMO_ARM: f32 = 36.;
/// Overlay colors drawn over the 3D image. They are independent of the editor
/// theme so they stay legible over any material or environment.
const ACTIVE_AXIS: u32 = 0xffffff;
const PIVOT: u32 = 0xf4f6f6;

#[derive(Clone, Copy)]
pub(crate) enum NavigationMode {
    Orbit,
    Pan,
    Zoom,
}

impl NavigationMode {
    pub(crate) fn from_modifiers(modifiers: gpui::Modifiers) -> Self {
        if modifiers.control {
            Self::Zoom
        } else if modifiers.shift {
            Self::Pan
        } else {
            Self::Orbit
        }
    }

    fn apply(self, camera: &mut supersolid_core::Camera, delta: Vec2, height: f32) {
        match self {
            Self::Orbit => camera.orbit(delta),
            Self::Pan => camera.pan_in_viewport(delta, height),
            Self::Zoom => camera.zoom(-delta.y),
        }
    }
}

/// AppKit's momentum updates arrive after Ended without a new Started phase.
/// Keep their navigation mode when a modifier is released after lifting fingers.
#[derive(Default)]
pub(crate) struct TrackpadGesture {
    modifiers: gpui::Modifiers,
    momentum: bool,
}

impl TrackpadGesture {
    fn event(&mut self, event: &ScrollEvent) -> ScrollEvent {
        let mut event = event.clone();
        if event.delta.precise() {
            match event.touch_phase {
                gpui::TouchPhase::Started => {
                    self.momentum = false;
                    self.modifiers = event.modifiers;
                }
                gpui::TouchPhase::Ended => self.momentum = true,
                gpui::TouchPhase::Moved if !self.momentum => self.modifiers = event.modifiers,
                _ => {}
            }
            event.modifiers = self.modifiers;
        }
        event
    }
}

pub(crate) fn mouse_point(point: Point<Pixels>) -> Vec2 {
    Vec2::new(point.x.into(), point.y.into())
}

/// GPUI on macOS turns Ctrl with the left button into a right button without
/// Ctrl. Ctrl snaps, subtracts and inverts here, so the button the user
/// pressed is put back. A real right button keeps its Ctrl flag, which is
/// how the two are told apart while Ctrl is held.
fn undo_ctrl_remap(button: &mut MouseButton, modifiers: &mut Modifiers, held: Modifiers) {
    if *button == MouseButton::Right && held.control && !modifiers.control {
        *button = MouseButton::Left;
        modifiers.control = true;
    }
}

/// Modelling modes match the display's backing pixels. Keep the path tracer's
/// logical-pixel budget, and fit oversized viewports uniformly to avoid stretching
/// geometry. Align only after scaling because the NV12 planes need even dimensions.
pub(crate) fn render_dimensions(
    logical: Size<Pixels>,
    backing_scale: f32,
    mode: RenderMode,
) -> (u32, u32) {
    let scale = if !mode.progressive() && backing_scale.is_finite() && backing_scale > 0. {
        backing_scale as f64
    } else {
        1.
    };
    let width = f32::from(logical.width).max(0.) as f64 * scale;
    let height = f32::from(logical.height).max(0.) as f64 * scale;
    if !width.is_finite() || !height.is_finite() || width <= 0. || height <= 0. {
        return (2, 2);
    }
    let fit = (2560. / width).min(1600. / height).min(1.);
    let even =
        |value: f64, limit| (((value * fit).ceil() as u32).max(2).div_ceil(2) * 2).min(limit);
    (even(width, 2560), even(height, 1600))
}

pub(crate) fn project(world: Vec3, matrix: Mat4, bounds: Bounds<Pixels>) -> Option<Point<Pixels>> {
    let clip = matrix * world.extend(1.);
    if clip.w <= 0.00001 {
        return None;
    }
    let ndc = clip.truncate() / clip.w;
    if !(0. ..=1.).contains(&ndc.z) {
        return None;
    }
    Some(point(
        bounds.origin.x + bounds.size.width * (ndc.x * 0.5 + 0.5),
        bounds.origin.y + bounds.size.height * (0.5 - ndc.y * 0.5),
    ))
}

/// The part of the endless line through `center` along `direction` that
/// crosses the viewport. It is clipped before the perspective divide: in most
/// views one end runs behind the camera, where a point has no place on screen,
/// and near the camera plane coordinates grow past what a path can hold.
fn guide_line(
    center: Vec3,
    direction: Vec3,
    matrix: Mat4,
    bounds: Bounds<Pixels>,
) -> Option<[Point<Pixels>; 2]> {
    let at = (matrix * center.extend(1.)).as_dvec4();
    let along = (matrix * direction.extend(0.)).as_dvec4();
    let (mut from, mut to) = (f64::NEG_INFINITY, f64::INFINITY);
    // In front of the camera, and inside each side of the view.
    for (value, slope) in [
        (at.w - 1e-5, along.w),
        (at.w + at.x, along.w + along.x),
        (at.w - at.x, along.w - along.x),
        (at.w + at.y, along.w + along.y),
        (at.w - at.y, along.w - along.y),
    ] {
        if slope.abs() < 1e-12 {
            if value < 0. {
                return None;
            }
        } else if slope > 0. {
            from = from.max(-value / slope);
        } else {
            to = to.min(-value / slope);
        }
    }
    // A line straight at the viewer is a point, with no end to draw to.
    if !(from < to && from.is_finite() && to.is_finite()) {
        return None;
    }
    Some([from, to].map(|t| {
        let clip = at + along * t;
        point(
            bounds.origin.x + bounds.size.width * ((clip.x / clip.w) as f32 * 0.5 + 0.5),
            bounds.origin.y + bounds.size.height * (0.5 - (clip.y / clip.w) as f32 * 0.5),
        )
    }))
}

/// Where a finished frame is drawn in `bounds`. One rendered before the
/// viewport was resized keeps its shape instead of stretching: the field of
/// view is measured up the view, so at the full height it still lines up with
/// everything drawn over it.
fn frame_bounds(width: u32, height: u32, bounds: Bounds<Pixels>) -> Bounds<Pixels> {
    let shape = width as f32 / height.max(1) as f32;
    let current = f32::from(bounds.size.width) / f32::from(bounds.size.height).max(1.);
    // Frame sizes round up to even pixels, which is not a different shape.
    if (shape / current.max(0.001) - 1.).abs() < 0.01 {
        return bounds;
    }
    let width = bounds.size.height * shape;
    Bounds::new(
        point(bounds.center().x - width * 0.5, bounds.origin.y),
        size(width, bounds.size.height),
    )
}

fn line(window: &mut Window, points: &[Point<Pixels>], color: u32, width: f32) {
    if points.len() < 2 {
        return;
    }
    let mut path = PathBuilder::stroke(px(width));
    path.move_to(points[0]);
    for p in &points[1..] {
        path.line_to(*p);
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, rgb(color));
    }
}

fn measurement_label(
    text: String,
    center: Point<Pixels>,
    bounds: Bounds<Pixels>,
    color: u32,
    background: u32,
    window: &mut Window,
    cx: &mut gpui::App,
) -> Option<Bounds<Pixels>> {
    let run = TextRun {
        len: text.len(),
        font: window.text_style().font(),
        color: rgb(color).into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let text = window
        .text_system()
        .shape_line(text.into(), px(11.), &[run], None);
    let label_bounds = Bounds::new(
        center - point((text.width + px(10.)) * 0.5, px(10.)),
        size(text.width + px(10.), px(20.)),
    );
    if !bounds.contains(&label_bounds.origin) || !bounds.contains(&label_bounds.bottom_right()) {
        return None;
    }
    window.paint_quad(
        fill(label_bounds, rgb(background))
            .corner_radii(px(4.))
            .border_widths(px(1.))
            .border_color(gpui::rgba(0xffffff1f)),
    );
    let _ = text.paint(
        label_bounds.origin + point(px(5.), px(2.)),
        px(16.),
        gpui::TextAlign::Left,
        None,
        window,
        cx,
    );
    Some(label_bounds)
}

fn paint_measurements(
    measurements: &SelectionMeasurements,
    matrix: Mat4,
    bounds: Bounds<Pixels>,
    colors: crate::theme::Colors,
    window: &mut Window,
    cx: &mut gpui::App,
) {
    let Some(world) = measurements.bounds else {
        return;
    };
    let world_center = (world.min + world.max) * 0.5;
    let projected_center = project(world_center, matrix, bounds).map(mouse_point);
    let mut labels: Vec<Bounds<Pixels>> = Vec::new();
    for axis in 0..3 {
        let mut end = world.min;
        end[axis] = world.max[axis];
        let (Some(a), Some(b)) = (
            project(world.min, matrix, bounds),
            project(end, matrix, bounds),
        ) else {
            continue;
        };
        let (a, b) = (mouse_point(a), mouse_point(b));
        if a.distance(b) < 42. {
            continue;
        }
        let direction = (b - a).normalize();
        let mut normal = Vec2::new(-direction.y, direction.x);
        if projected_center.is_some_and(|center| normal.dot((a + b) * 0.5 - center) < 0.) {
            normal = -normal;
        }
        let (start, end) = (a + normal * 18., b + normal * 18.);
        let points = [start, end].map(|p| point(px(p.x), px(p.y)));
        // A contrasting under-stroke keeps guides legible over every material.
        line(window, &points, colors.overlay, 3.5);
        line(window, &points, colors.axis[axis], 1.25);
        for (from, to) in [
            (a + normal * 7., start + normal * 4.),
            (b + normal * 7., end + normal * 4.),
        ] {
            let points = [from, to].map(|p| point(px(p.x), px(p.y)));
            line(window, &points, colors.overlay, 3.);
            line(window, &points, colors.axis[axis], 1.25);
        }
        let midpoint = (start + end) * 0.5 + normal * 12.;
        let position = point(px(midpoint.x), px(midpoint.y));
        if !labels.iter().any(|label| {
            label.intersects(&Bounds::new(
                position - point(px(40.), px(10.)),
                size(px(80.), px(20.)),
            ))
        }) && let Some(label) = measurement_label(
            format!(
                "{} {}",
                ["X", "Y", "Z"][axis],
                measurement_value(world.dimensions()[axis] as f64)
            ),
            position,
            bounds,
            colors.axis_text[axis],
            colors.overlay,
            window,
            cx,
        ) {
            labels.push(label);
        }
    }
    for [a, b] in &measurements.edges {
        let (Some(start), Some(end), Some(midpoint)) = (
            project(*a, matrix, bounds),
            project(*b, matrix, bounds),
            project((*a + *b) * 0.5, matrix, bounds),
        ) else {
            continue;
        };
        if mouse_point(start).distance(mouse_point(end)) < 34. {
            continue;
        }
        let position = midpoint + point(px(0.), px(-13.));
        if !labels.iter().any(|label| {
            label.intersects(&Bounds::new(
                position - point(px(32.), px(10.)),
                size(px(64.), px(20.)),
            ))
        }) && let Some(label) = measurement_label(
            measurement_value(a.as_dvec3().distance(b.as_dvec3())),
            position,
            bounds,
            colors.accent_text,
            colors.overlay,
            window,
            cx,
        ) {
            labels.push(label);
        }
    }
}

fn rotation_ring(
    center: Vec3,
    basis: glam::Mat3,
    axis: usize,
    radius: f32,
    matrix: Mat4,
    bounds: Bounds<Pixels>,
) -> Vec<Point<Pixels>> {
    (0..=64)
        .filter_map(|i| {
            let angle = i as f32 / 64. * std::f32::consts::TAU;
            project(
                center
                    + radius
                        * (basis.col((axis + 1) % 3) * angle.cos()
                            + basis.col((axis + 2) % 3) * angle.sin()),
                matrix,
                bounds,
            )
        })
        .collect()
}

/// Test the surface depth at a projected point, including orthographic cameras.
#[cfg(test)]
fn visible_point(scene: &supersolid_core::Scene, point: Vec3) -> bool {
    visible_in_query(
        scene.camera,
        &supersolid_core::SurfaceQuery::new(scene),
        point,
    )
}

/// Selected mesh components (or the outlines of other selected objects),
/// clipped to what the camera sees: the pieces of every outline in view,
/// the faces wholly in view (filled) and the vertices in view.
#[derive(Default)]
pub(crate) struct ComponentHighlight {
    pub fills: Vec<Vec<Vec3>>,
    /// The visible parts of faces an occluder cuts.
    pub pieces: Vec<Vec<Vec3>>,
    pub runs: Vec<Vec<Vec3>>,
    pub markers: Vec<Vec3>,
}

/// Pieces of a segment shorter than this many pixels are not split further:
/// an occlusion boundary is found to within it.
const CLIP_PIXELS: f32 = 2.0;
/// Segments in view at both ends and the middle are still split down to
/// this length, so an occluder narrower than a segment is not missed.
const CLIP_SAMPLE_PIXELS: f32 = 40.0;

/// Parameter intervals along a segment, in order.
type Spans = Vec<(f32, f32)>;

/// Visibility of mesh points and edges for one camera, shared between the
/// components that meet at them: each vertex and each edge is tested once.
struct Clipper<'a> {
    camera: supersolid_core::Camera,
    query: &'a supersolid_core::SurfaceQuery,
    matrix: Mat4,
    bounds: Bounds<Pixels>,
    /// The camera's view matrix, eye and backward direction, and world
    /// units per pixel per unit of depth, computed once per highlight.
    view: Mat4,
    eye: Vec3,
    backward: Vec3,
    pixel: f32,
    vertices: std::collections::HashMap<(u64, u32), bool>,
    /// Visible parameter spans along each edge, from its lower vertex index.
    edges: std::collections::HashMap<(u64, u32, u32), Rc<Spans>>,
    rays: usize,
}

impl Clipper<'_> {
    /// Whether `point` (on a mesh) is in view. It is tested a fraction of a
    /// pixel toward the eye: a ray to a vertex at a grazing angle meets the
    /// faces around it within rounding of the vertex itself, and would read
    /// the mesh as hiding its own outline.
    /// The same test as [`visible_in_query`], with the camera's matrices
    /// computed once rather than per ray.
    fn visible(&mut self, point: Vec3) -> bool {
        self.rays += 1;
        let depth = -self.view.transform_point3(point).z;
        if depth <= 0. {
            return false;
        }
        let (toward, origin) = if self.camera.orthographic {
            (self.backward, point + self.backward * depth)
        } else {
            ((self.eye - point).normalize_or_zero(), self.eye)
        };
        let reach = if self.camera.orthographic {
            self.camera.distance
        } else {
            depth
        };
        let point = point + toward * (reach * self.pixel * 0.5);
        let distance = point.distance(origin);
        !self.query.occludes(
            supersolid_core::Ray {
                origin,
                direction: (point - origin).normalize_or_zero(),
            },
            distance - (distance * 0.0001).max(0.0001),
        )
    }

    fn vertex(&mut self, object: u64, index: u32, point: Vec3) -> bool {
        if let Some(seen) = self.vertices.get(&(object, index)) {
            return *seen;
        }
        let seen = self.visible(point);
        self.vertices.insert((object, index), seen);
        seen
    }

    fn span(&self, a: Vec3, b: Vec3) -> f32 {
        match (
            project(a, self.matrix, self.bounds),
            project(b, self.matrix, self.bounds),
        ) {
            (Some(a), Some(b)) => mouse_point(a).distance(mouse_point(b)),
            _ => 0.,
        }
    }

    /// Visible spans of the edge between vertices `i` and `j` (world `a`
    /// and `b`), as parameters from `a` to `b`.
    fn edge(&mut self, object: u64, [i, j]: [u32; 2], [a, b]: [Vec3; 2]) -> Vec<(f32, f32)> {
        let key = (object, i.min(j), i.max(j));
        let spans = match self.edges.get(&key) {
            Some(spans) => spans.clone(),
            None => {
                let (low, high) = if i <= j { (a, b) } else { (b, a) };
                let (vl, vh) = (
                    self.vertex(object, key.1, low),
                    self.vertex(object, key.2, high),
                );
                let mut spans = Vec::new();
                self.refine(low, high, (0., 1.), (vl, vh), 0, &mut spans);
                let spans = Rc::new(merge_spans(spans));
                self.edges.insert(key, spans.clone());
                spans
            }
        };
        if i <= j {
            spans.to_vec()
        } else {
            spans.iter().rev().map(|&(s, e)| (1. - e, 1. - s)).collect()
        }
    }

    /// Splits `a`–`b` between parameters `t` until each piece is in view
    /// or hidden at both ends and its middle, or is a couple of pixels long.
    fn refine(
        &mut self,
        a: Vec3,
        b: Vec3,
        (t0, t1): (f32, f32),
        (v0, v1): (bool, bool),
        depth: u32,
        out: &mut Vec<(f32, f32)>,
    ) {
        let span = self.span(a.lerp(b, t0), a.lerp(b, t1));
        if span <= CLIP_PIXELS || depth >= 10 {
            if v0 && v1 {
                out.push((t0, t1));
            }
            return;
        }
        let tm = (t0 + t1) * 0.5;
        let vm = self.visible(a.lerp(b, tm));
        if v0 == v1 && v1 == vm && span <= CLIP_SAMPLE_PIXELS {
            if v0 {
                out.push((t0, t1));
            }
            return;
        }
        self.refine(a, b, (t0, tm), (v0, vm), depth + 1, out);
        self.refine(a, b, (tm, t1), (vm, v1), depth + 1, out);
    }

    /// Whether a polygon faces the camera (back faces at a silhouette show
    /// an edge, never their inside).
    fn facing(&self, points: &[Vec3]) -> bool {
        let mut normal = Vec3::ZERO;
        for (k, a) in points.iter().enumerate() {
            normal += a.cross(points[(k + 1) % points.len()]);
        }
        let center = points.iter().sum::<Vec3>() / points.len() as f32;
        let toward = if self.camera.orthographic {
            self.backward
        } else {
            self.eye - center
        };
        normal.dot(toward) > 0.
    }

    /// The visible pieces of a polyline over mesh vertices, joined into
    /// runs wherever consecutive pieces meet.
    fn runs(&mut self, object: u64, indices: &[u32], points: &[Vec3], out: &mut Vec<Vec<Vec3>>) {
        fn flush(run: &mut Vec<Vec3>, out: &mut Vec<Vec<Vec3>>) {
            if run.len() > 1 {
                out.push(std::mem::take(run));
            } else {
                run.clear();
            }
        }
        let mut run: Vec<Vec3> = Vec::new();
        for k in 0..indices.len().saturating_sub(1) {
            let (a, b) = (points[k], points[k + 1]);
            let mut reached = false;
            for (s, e) in self.edge(object, [indices[k], indices[k + 1]], [a, b]) {
                // A piece from the shared vertex continues the run there.
                if s > 0. || run.is_empty() {
                    flush(&mut run, out);
                    run.push(if s > 0. { a.lerp(b, s) } else { a });
                }
                if e < 1. {
                    run.push(a.lerp(b, e));
                    flush(&mut run, out);
                } else {
                    run.push(b);
                    reached = true;
                }
            }
            // A hidden end breaks the run at this vertex.
            if !reached {
                flush(&mut run, out);
            }
        }
        flush(&mut run, out);
    }
}

/// Spans sorted and joined where they touch.
fn merge_spans(mut spans: Vec<(f32, f32)>) -> Vec<(f32, f32)> {
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut merged: Vec<(f32, f32)> = Vec::with_capacity(spans.len());
    for (s, e) in spans {
        match merged.last_mut() {
            Some(last) if s <= last.1 + 1.0e-6 => last.1 = last.1.max(e),
            _ => merged.push((s, e)),
        }
    }
    merged
}

/// What the component highlight is built from.
#[derive(Clone, PartialEq)]
struct HighlightKey {
    revision: u64,
    camera: supersolid_core::Camera,
    bounds: Bounds<Pixels>,
    mode: EditMode,
    active: Option<u64>,
    shown: Rc<crate::app::selection::ShownComponents>,
    others: Vec<u64>,
}

thread_local! {
    static HIGHLIGHT: std::cell::RefCell<Option<(HighlightKey, Rc<ComponentHighlight>)>> =
        const { std::cell::RefCell::new(None) };
    static OUTLINES: std::cell::RefCell<Option<OutlineCache>> =
        const { std::cell::RefCell::new(None) };
}

/// Edges clipped along the selected objects that are not the active one, all
/// together. Every one takes a visibility ray or more each time the view
/// moves, so this holds a view change to a few milliseconds whatever is
/// selected.
const OUTLINE_EDGES: usize = 3000;

/// How a selected object that is not the active one is marked.
pub(crate) enum Outline {
    /// Its display edges, clipped to what the camera sees.
    Edges(Vec<[u32; 2]>),
    /// Its box, for an object with too many edges.
    Box([Vec3; 8]),
}

impl Outline {
    fn corners(&self) -> Option<&[Vec3; 8]> {
        match self {
            Self::Box(corners) => Some(corners),
            Self::Edges(_) => None,
        }
    }
}

/// The outlines of the objects listed, for one scene revision: finding the
/// edges of a mesh costs more than drawing them.
type OutlineCache = (u64, Vec<u64>, Rc<Vec<(u64, Outline)>>);

fn outlines(scene: &supersolid_core::Scene, others: &[u64]) -> Vec<(u64, Outline)> {
    // An equal share each, so what an object looks like does not depend on
    // the order the others were made in.
    let share = OUTLINE_EDGES / others.len().max(1);
    others
        .iter()
        .filter_map(|&id| Some((id, outline(&scene.mesh_instance(id)?, share)?)))
        .collect()
}

fn outline(object: &supersolid_core::MeshInstance, share: usize) -> Option<Outline> {
    let mesh = object.mesh;
    let faces = mesh.faces.len();
    // Judged by its faces first, without finding the edges: a closed mesh has
    // at least three edges to every two faces, and a part shows only the few
    // between its faces.
    let small = if mesh.has_groups() {
        faces <= share * 16
    } else {
        faces * 3 <= share * 2
    };
    if small {
        let edges = mesh.display_edges();
        if edges.len() <= share {
            return Some(Outline::Edges(edges));
        }
    }
    let WorldBounds { min, max } = WorldBounds::from_points(mesh.positions.iter().copied())?;
    Some(Outline::Box(std::array::from_fn(|corner| {
        object.world_transform.transform_point3(Vec3::new(
            if corner & 1 == 0 { min.x } else { max.x },
            if corner & 2 == 0 { min.y } else { max.y },
            if corner & 4 == 0 { min.z } else { max.z },
        ))
    })))
}

fn box_edges(corners: &[Vec3; 8], runs: &mut Vec<Vec<Vec3>>) {
    for axis in [1, 2, 4] {
        for corner in (0..8).filter(|corner| corner & axis == 0) {
            runs.push(vec![corners[corner], corners[corner | axis]]);
        }
    }
}

/// Clips the selected components of `active` and the outlines of `others`
/// (other selected objects) to what the camera sees. Returns the highlight
/// and how many visibility rays it took.
pub(crate) fn clip_highlight(
    scene: &supersolid_core::Scene,
    query: &supersolid_core::SurfaceQuery,
    bounds: Bounds<Pixels>,
    active: Option<u64>,
    elements: &BTreeSet<supersolid_core::MeshElement>,
    others: &[(u64, Outline)],
) -> (ComponentHighlight, usize) {
    let camera = scene.camera;
    let aspect = f32::from(bounds.size.width) / f32::from(bounds.size.height).max(1.);
    let view = camera.view_matrix();
    let mut clipper = Clipper {
        camera,
        query,
        matrix: camera.projection_matrix(aspect) * view,
        bounds,
        view,
        eye: camera.position(),
        backward: view.inverse().z_axis.truncate(),
        pixel: (camera.fov_y * 0.5).tan() * 2. / f32::from(bounds.size.height).max(1.),
        vertices: Default::default(),
        edges: Default::default(),
        rays: 0,
    };
    let mut highlight = ComponentHighlight::default();
    // Components index the cage (the base mesh before modifiers).
    let instance = |id: u64| match elements.is_empty() {
        true => scene.mesh_instance(id),
        false => scene.cage_instance(id),
    };
    if let Some(object) = active.and_then(instance) {
        let world = |i: u32| {
            object
                .world_transform
                .transform_point3(object.mesh.positions[i as usize])
        };
        for element in elements {
            let indices = element.vertex_indices(object.mesh);
            if indices.is_empty() {
                continue;
            }
            let points: Vec<Vec3> = indices.iter().map(|&i| world(i)).collect();
            match element {
                supersolid_core::MeshElement::Vertex(_) => {
                    if clipper.vertex(object.id, indices[0], points[0]) {
                        highlight.markers.push(points[0]);
                    }
                }
                supersolid_core::MeshElement::Edge(_) => {
                    let before = highlight.runs.len();
                    clipper.runs(object.id, &indices, &points, &mut highlight.runs);
                    if highlight.runs.len() > before {
                        for (&i, &p) in indices.iter().zip(&points) {
                            if clipper.vertex(object.id, i, p) {
                                highlight.markers.push(p);
                            }
                        }
                    }
                }
                supersolid_core::MeshElement::Face(_) => {
                    let mut ring = indices.clone();
                    ring.push(indices[0]);
                    let mut closed = points.clone();
                    closed.push(points[0]);
                    clipper.runs(object.id, &ring, &closed, &mut highlight.runs);
                    // Filled whole when wholly in view (its whole outline and
                    // its middle). A face an occluder cuts is tinted only
                    // where it shows: its visible outline pieces in order,
                    // joined across each hidden stretch by a chord. Faces are
                    // a few pixels across, so the chord follows the
                    // occluder's outline to well under a pixel, and the
                    // outline clipping has already paid for every ray.
                    let spans: Vec<Spans> = (0..indices.len())
                        .map(|k| {
                            clipper.edge(
                                object.id,
                                [ring[k], ring[k + 1]],
                                [closed[k], closed[k + 1]],
                            )
                        })
                        .collect();
                    let whole = spans.iter().all(|s| s[..] == [(0., 1.)]);
                    let center = points.iter().sum::<Vec3>() / points.len() as f32;
                    if whole && clipper.visible(center) {
                        highlight.fills.push(points);
                    } else if !whole && clipper.facing(&points) {
                        let mut part: Vec<Vec3> = Vec::new();
                        for (k, spans) in spans.iter().enumerate() {
                            let (a, b) = (closed[k], closed[k + 1]);
                            for &(s, e) in spans {
                                let start = a.lerp(b, s);
                                if part.last().is_none_or(|p| p.distance(start) > 1.0e-6) {
                                    part.push(start);
                                }
                                part.push(a.lerp(b, e));
                            }
                        }
                        if part.len() > 2 && part[0].distance(part[part.len() - 1]) <= 1.0e-6 {
                            part.pop();
                        }
                        if part.len() > 2 {
                            highlight.pieces.push(part);
                        }
                    }
                }
            }
        }
    }
    for (id, outline) in others {
        match outline {
            Outline::Edges(edges) => {
                let Some(object) = scene.mesh_instance(*id) else {
                    continue;
                };
                // Parts outline their B-rep edges, not tessellation diagonals.
                for edge in edges {
                    let points = edge.map(|i| {
                        object
                            .world_transform
                            .transform_point3(object.mesh.positions[i as usize])
                    });
                    clipper.runs(*id, edge, &points, &mut highlight.runs);
                }
            }
            Outline::Box(corners) => box_edges(corners, &mut highlight.runs),
        }
    }
    (highlight, clipper.rays)
}

pub(crate) fn visible_in_query(
    camera: supersolid_core::Camera,
    query: &supersolid_core::SurfaceQuery,
    point: Vec3,
) -> bool {
    let view_point = camera.view_matrix().transform_point3(point);
    if view_point.z >= 0. {
        return false;
    }
    let origin = if camera.orthographic {
        point + camera.view_matrix().inverse().z_axis.truncate() * (-view_point.z)
    } else {
        camera.position()
    };
    let distance = point.distance(origin);
    !query.occludes(
        supersolid_core::Ray {
            origin,
            direction: (point - origin).normalize_or_zero(),
        },
        distance - (distance * 0.0001).max(0.0001),
    )
}

fn pick_component(
    scene: &supersolid_core::Scene,
    query: &supersolid_core::SurfaceQuery,
    mode: EditMode,
    pointer: Vec2,
    bounds: Bounds<Pixels>,
) -> Option<(u64, [u32; 2])> {
    let aspect = f32::from(bounds.size.width) / f32::from(bounds.size.height).max(1.);
    let matrix = scene.camera.projection_matrix(aspect) * scene.camera.view_matrix();
    let mut closest = 10.0;
    let mut picked = None;
    // CAD parts show a regenerated tessellation, not editable components.
    for object in scene
        .mesh_instances()
        .filter(|o| scene.is_effectively_visible(o.id) && o.selectable && o.data.is_editable_mesh())
    {
        let candidates: Box<dyn Iterator<Item = [u32; 2]>> = if mode == EditMode::Vertex {
            Box::new((0..object.mesh.positions.len() as u32).map(|i| [i, i]))
        } else {
            Box::new(object.mesh.edges().into_iter())
        };
        for indices in candidates {
            let a = object
                .world_transform
                .transform_point3(object.mesh.positions[indices[0] as usize]);
            let b = object
                .world_transform
                .transform_point3(object.mesh.positions[*indices.last().unwrap() as usize]);
            let (Some(pa), Some(pb)) = (project(a, matrix, bounds), project(b, matrix, bounds))
            else {
                continue;
            };
            let pa = mouse_point(pa);
            let pb = mouse_point(pb);
            let t =
                ((pointer - pa).dot(pb - pa) / (pb - pa).length_squared().max(1e-10)).clamp(0., 1.);
            let distance = pointer.distance(pa.lerp(pb, t));
            let wa = (matrix * a.extend(1.)).w;
            let wb = (matrix * b.extend(1.)).w;
            let world_t = t * wa / ((1. - t) * wb + t * wa);
            if distance < closest && visible_in_query(scene.camera, query, a.lerp(b, world_t)) {
                closest = distance;
                picked = Some((object.id, indices));
            }
        }
    }
    picked
}

#[derive(Default, Clone, Copy)]
pub(crate) struct BoxSelection {
    pub start: Option<Vec2>,
    pub current: Vec2,
    pub extend: bool,
    pub subtract: bool,
}

impl Studio {
    /// World-space extents of the visible selection, shared with verification
    /// and independent of camera projection or measurement display preference.
    pub(crate) fn selection_dimensions(&self) -> Option<Vec3> {
        self.selection_measurements()
            .bounds
            .map(WorldBounds::dimensions)
    }

    pub(crate) fn selection_measurements(&self) -> Rc<SelectionMeasurements> {
        let objects = self.selected_ids();
        let components = self.shown_components();
        let mut cache = self.measurement_cache.borrow_mut();
        if let Some(cache) = cache.as_ref()
            && cache.objects == objects
            && cache.components == components
            && cache.mode == self.edit_mode
        {
            return cache.values.clone();
        }
        let values = Rc::new(measure_selection(
            &self.scene,
            &objects,
            &components.elements,
            self.edit_mode,
        ));
        *cache = Some(MeasurementCache {
            objects,
            components,
            mode: self.edit_mode,
            values: values.clone(),
        });
        values
    }

    fn orientation_gizmo(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = self.theme_colors();
        let view = self.scene.camera.view_matrix();
        let mut directions = Vec::with_capacity(6);
        for (axis, positive, negative, positive_hint, negative_hint) in [
            (
                0,
                Command::ViewRight,
                Command::ViewLeft,
                "Right view · click again for Left",
                "Left view · click again for Right",
            ),
            (
                1,
                Command::ViewTop,
                Command::ViewBottom,
                "Top view · click again for Bottom",
                "Bottom view · click again for Top",
            ),
            (
                2,
                Command::ViewFront,
                Command::ViewBack,
                "Front view · click again for Back",
                "Back view · click again for Front",
            ),
        ] {
            for positive_axis in [false, true] {
                let sign = if positive_axis { 1. } else { -1. };
                let vector = view.transform_vector3(glam::Mat3::IDENTITY.col(axis) * sign);
                let (target, opposite, hint) = if positive_axis {
                    (positive, negative, positive_hint)
                } else {
                    (negative, positive, negative_hint)
                };
                let active = self.scene.camera.orthographic && vector.z > 0.99999;
                directions.push((
                    vector,
                    axis,
                    positive_axis,
                    if active { opposite } else { target },
                    hint,
                    active,
                ));
            }
        }
        // Far-side handles paint first. Clicking the facing handle again reverses
        // it, so the opposite view remains reachable when two handles coincide.
        directions.sort_by(|a, b| a.0.z.total_cmp(&b.0.z));
        // In a view down an axis, that axis's far handle sits right behind its
        // near one and would only muddle its label: it is left out.
        let covered: Vec<bool> = directions
            .iter()
            .map(|(vector, ..)| {
                vector.z < -0.5
                    && directions.iter().any(|(other, ..)| {
                        other.z > 0.5
                            && (other.truncate() - vector.truncate()).length() * GIZMO_ARM < 9.
                    })
            })
            .collect();
        let mut gizmo = div()
            .absolute()
            .top(px(GIZMO_TOP))
            .right(px(GIZMO_RIGHT))
            .w(px(GIZMO_SIZE))
            .h(px(GIZMO_SIZE));
        let center = GIZMO_SIZE * 0.5;
        for ((vector, axis, positive, command, hint, active), covered) in
            directions.into_iter().zip(covered)
        {
            if covered {
                continue;
            }
            // Positive axes are labelled solid discs; negative axes are quiet
            // rings, so the dominant directions read at a glance. Handles
            // shrink and fade as they turn away from the viewer.
            let depth = vector.z.clamp(-1., 1.);
            let side = if positive { 20. } else { 15. } * (0.86 + 0.14 * depth);
            let fade = if depth < 0. {
                0.62 + 0.38 * (1. + depth)
            } else {
                1.
            };
            let color = colors.axis[axis];
            let mut handle = div()
                .id(("view-axis", axis * 2 + usize::from(positive)))
                .absolute()
                .left(px(center - side * 0.5 + vector.x * GIZMO_ARM))
                .top(px(center - side * 0.5 - vector.y * GIZMO_ARM))
                .size(px(side))
                .opacity(fade)
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(10.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .cursor_pointer()
                .tooltip(crate::ui::components::tip(colors, hint, None))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |studio, _, window, cx| {
                    cx.stop_propagation();
                    studio.execute(command, window, cx);
                }));
            handle = if positive {
                handle
                    .bg(rgb(color))
                    .text_color(rgb(0x14161a))
                    .border_2()
                    .border_color(if active {
                        gpui::rgba(0xffffffff)
                    } else {
                        gpui::rgba(0x00000000)
                    })
                    .hover(|style| style.border_color(gpui::rgba(0xffffffe6)))
                    .child(["X", "Y", "Z"][axis])
            } else {
                let mut ring = crate::ui::tokens::hex(color);
                ring.a = 0.85;
                let mut fill = ring;
                fill.a = if active { 0.7 } else { 0.22 };
                handle
                    .bg(fill)
                    .border_1()
                    .border_color(ring)
                    .hover(move |style| {
                        let mut hover = ring;
                        hover.a = 0.6;
                        style.bg(hover)
                    })
            };
            gizmo = gizmo.child(handle);
        }
        gizmo.into_any_element()
    }

    pub(crate) fn finish_box_select(&mut self, cx: &mut Context<Self>) {
        let Some(selection) = self.box_select.take() else {
            return;
        };
        let Some(start) = selection.start else {
            return;
        };
        let bounds = self.bounds.get();
        let aspect = f32::from(bounds.size.width) / f32::from(bounds.size.height).max(1.);
        let matrix = self.scene.camera.projection_matrix(aspect) * self.scene.camera.view_matrix();
        let low = start.min(selection.current);
        let high = start.max(selection.current);
        if self.edit_mode == EditMode::Object {
            let mut ids = if selection.extend || selection.subtract {
                self.selected_ids()
            } else {
                Default::default()
            };
            for object in self
                .scene
                .mesh_instances()
                .filter(|o| o.selectable && self.scene.is_effectively_visible(o.id))
            {
                if let Some(p) = project(
                    object.world_transform.transform_point3(Vec3::ZERO),
                    matrix,
                    bounds,
                )
                .map(mouse_point)
                    && p.cmpge(low).all()
                    && p.cmple(high).all()
                {
                    if selection.subtract {
                        ids.remove(&object.id);
                    } else {
                        ids.insert(object.id);
                    }
                }
            }
            self.select_objects(ids, self.selected);
            self.status = self.objects_summary();
            self.invalidate(false, cx);
            return;
        }
        let query = self.visibility_query();
        let candidates = self.all_components();
        let mut elements = if selection.extend || selection.subtract {
            self.component_elements()
        } else {
            Default::default()
        };
        if let Some(object) = self.selected_object() {
            for element in candidates {
                let vertices = element.vertex_indices(object.mesh);
                let center = vertices
                    .iter()
                    .map(|i| {
                        object
                            .world_transform
                            .transform_point3(object.mesh.positions[*i as usize])
                    })
                    .sum::<Vec3>()
                    / vertices.len() as f32;
                if let Some(p) = project(center, matrix, bounds).map(mouse_point)
                    && p.cmpge(low).all()
                    && p.cmple(high).all()
                    && visible_in_query(self.scene.camera, query, center)
                {
                    if selection.subtract {
                        elements.remove(&element);
                    } else {
                        elements.insert(element);
                    }
                }
            }
        }
        self.set_components(elements);
        self.status = self.component_summary();
        cx.notify();
    }

    /// The bounds of the faces and edges selected on the part being edited, or
    /// of the whole part. The middle of the box, not the mean of the points:
    /// the many points around a hole would pull a mean toward it.
    fn part_selection_frame(&self, id: u64) -> Option<(Vec3, f32)> {
        let object = self
            .scene
            .mesh_instance(id)
            .filter(|_| self.scene.is_effectively_visible(id))?;
        let mesh = object.mesh;
        let groups: BTreeSet<u32> = self
            .selected_edit_faces(id)
            .iter()
            .map(|(group, _)| *group)
            .collect();
        let mut selected: Vec<u32> = mesh
            .faces
            .iter()
            .zip(&mesh.groups)
            .filter(|(_, group)| groups.contains(group))
            .flat_map(|(face, _)| face.iter().copied())
            .collect();
        if let Some(topology) = self.part_topology(id) {
            for edge in self.selected_edit_edges(id) {
                selected.extend(&topology.edges[edge].points);
            }
        }
        let world = |point: &Vec3| object.world_transform.transform_point3(*point);
        let bounds = if selected.is_empty() {
            WorldBounds::from_points(mesh.positions.iter().map(world))
        } else {
            WorldBounds::from_points(selected.iter().map(|i| world(&mesh.positions[*i as usize])))
        }?;
        Some((
            (bounds.min + bounds.max) * 0.5,
            bounds.dimensions().length() * 0.5,
        ))
    }

    pub(crate) fn selection_frame(&self) -> Option<(Vec3, f32)> {
        if let Some(id) = self.part_editing() {
            return self.part_selection_frame(id);
        }
        if self.edit_mode.is_component() {
            let object = self.selected_object().filter(|object| object.visible)?;
            let face = self.component_vertices();
            if face.is_empty() {
                return None;
            }
            let points = face.iter().map(|index| {
                object
                    .world_transform
                    .transform_point3(object.mesh.positions[*index as usize])
            });
            let center = points.clone().sum::<Vec3>() / face.len() as f32;
            let radius = points
                .map(|point| point.distance(center))
                .fold(0.0_f32, f32::max);
            Some((center, radius))
        } else {
            let bounds: Vec<_> = self
                .selected_ids()
                .iter()
                .filter_map(|id| {
                    self.scene
                        .bounds(*id)
                        .or_else(|| crate::viewport_lights::frame(&self.scene, *id))
                })
                .collect();
            if bounds.is_empty() {
                return None;
            }
            let low = bounds
                .iter()
                .fold(Vec3::splat(f32::INFINITY), |p, (center, radius)| {
                    p.min(*center - Vec3::splat(*radius))
                });
            let high = bounds
                .iter()
                .fold(Vec3::splat(f32::NEG_INFINITY), |p, (center, radius)| {
                    p.max(*center + Vec3::splat(*radius))
                });
            if bounds.len() == 1 {
                Some(bounds[0])
            } else {
                Some(((low + high) * 0.5, (high - low).length() * 0.5))
            }
        }
    }

    /// The selected components (or other selected objects' outlines),
    /// clipped to what the camera sees. Cached per scene revision, camera,
    /// viewport and selection, so repaints reuse it and only a view change
    /// re-tests visibility: each vertex and edge once, with only the pieces
    /// that cross an occluder's outline split further.
    fn component_highlight(&self) -> Option<Rc<ComponentHighlight>> {
        let shown = self.shown_components();
        let others: Vec<u64> = if self.edit_mode == EditMode::Object {
            self.selected_ids()
                .into_iter()
                .filter(|id| Some(*id) != self.selected)
                .collect()
        } else {
            Vec::new()
        };
        if shown.elements.is_empty() && others.is_empty() {
            return None;
        }
        let key = HighlightKey {
            revision: self.scene_revision,
            camera: self.scene.camera,
            bounds: self.bounds.get(),
            mode: self.edit_mode,
            active: self.selected,
            shown,
            others,
        };
        HIGHLIGHT.with(|cache| {
            if let Some((cached, highlight)) = cache.borrow().as_ref()
                && *cached == key
            {
                return Some(highlight.clone());
            }
            let outlines = self.outlines(&key.others);
            let mut highlight = ComponentHighlight::default();
            // Nothing hides a box, so moving a large selection does not work
            // out again what the camera sees of the whole scene.
            if key.shown.elements.is_empty() && outlines.iter().all(|(_, o)| o.corners().is_some())
            {
                for corners in outlines.iter().filter_map(|(_, o)| o.corners()) {
                    box_edges(corners, &mut highlight.runs);
                }
            } else {
                (highlight, _) = clip_highlight(
                    &self.scene,
                    self.visibility_query(),
                    key.bounds,
                    key.active,
                    &key.shown.elements,
                    &outlines,
                );
            }
            let highlight = Rc::new(highlight);
            *cache.borrow_mut() = Some((key, highlight.clone()));
            Some(highlight)
        })
    }

    /// The outlines of `others`, kept until the scene or the list changes.
    fn outlines(&self, others: &[u64]) -> Rc<Vec<(u64, Outline)>> {
        OUTLINES.with(|cache| {
            if let Some((revision, listed, outlines)) = cache.borrow().as_ref()
                && *revision == self.scene_revision
                && *listed == others
            {
                return outlines.clone();
            }
            let found = Rc::new(outlines(&self.scene, others));
            *cache.borrow_mut() = Some((self.scene_revision, others.to_vec(), found.clone()));
            found
        })
    }

    pub(crate) fn viewport(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme_colors();
        let measurements = self
            .show_measurements
            .then(|| self.selection_measurements());
        let painted_measurements = measurements.clone();
        let geometry = self.shown_center().filter(|_| {
            self.selected
                .is_some_and(|id| self.scene.is_effectively_visible(id))
        });
        let highlight = self.component_highlight();
        let (face_wash, face_outline) = self.face_selection_style();
        let box_selection = self.box_select;
        let painted_generation = self.painted_generation.clone();
        let view = self.scene.camera.view_matrix();
        let camera = self.scene.camera;
        let bounds_cell = self.bounds.clone();
        let studio = cx.weak_entity();
        let presentation_studio = cx.weak_entity();
        let moved_outside = cx.listener(Self::mouse_moved_outside);
        let released = cx.listener(Self::drag_released);
        let edit_mode = self.edit_mode;
        let tool = self.tool;
        let constraint = self
            .transform_drag
            .as_ref()
            .map(|d| d.constraint)
            .unwrap_or_default();
        let axis = constraint.axis;
        let gizmo_basis = self
            .transform_drag
            .as_ref()
            .filter(|d| d.constraint.orientation == crate::transform::Orientation::Local)
            .map(|d| d.basis)
            .unwrap_or(glam::Mat3::IDENTITY);
        let transforming = self.transform_drag.is_some();
        let sketch_overlay = self.sketch_overlay();
        let tool_overlay = self.cad_tool_overlay();
        let light_glyphs = crate::viewport_lights::glyphs(&self.scene, &self.selected_ids());
        let rendered_view = self.settings.mode == RenderMode::Rendered;
        let model_overlay = self.model_overlay();
        let sculpt_overlay = self.sculpt_overlay();
        let canvas = canvas(
            move |bounds, window, cx| {
                if bounds_cell.replace(bounds).size != bounds.size {
                    // Layout runs while the view is borrowed. Defer its resize
                    // request until that borrow ends, without an idle poll loop.
                    cx.defer(move |cx| {
                        let _ = studio.update(cx, |s, cx| s.resize_viewport(cx));
                    });
                }
                window.insert_hitbox(bounds, HitboxBehavior::Normal)
            },
            move |bounds, hitbox, window, cx| {
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    // Over the viewport its own handler takes the motion.
                    if phase == DispatchPhase::Capture && !hitbox.is_hovered(window) {
                        moved_outside(event, window, cx);
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        released(event, window, cx);
                    }
                });
                // Layout is done and the frame had that long to finish: the
                // newest one is chosen only now.
                let (frame_image, frame_at) = presentation_studio
                    .update(cx, |s, cx| {
                        s.catch_up_frame(cx);
                        painted_generation.set(s.frame_generation);
                        let frame_at = s.frame.as_ref().map_or(bounds, |frame| {
                            frame_bounds(frame.width(), frame.height(), bounds)
                        });
                        #[cfg(target_os = "macos")]
                        if let Some(surface) = s.frame.as_ref().and_then(|f| f.native_surface()) {
                            window.paint_surface(frame_at, gpui_surface(surface));
                        }
                        (s.frame_image.clone(), frame_at)
                    })
                    .unwrap_or((None, bounds));
                if let Some(image) = frame_image
                    && let Err(error) =
                        window.paint_image(bounds, frame_at, Default::default(), image, 0, false)
                {
                    let error = format!("Viewport presentation failed: {error:#}");
                    cx.defer(move |cx| {
                        let _ = presentation_studio.update(cx, |s, cx| {
                            if s.render_error.as_ref() != Some(&error) {
                                s.status = error.clone();
                                s.render_error = Some(error);
                                cx.notify();
                            }
                        });
                    });
                }
                let aspect = f32::from(bounds.size.width) / f32::from(bounds.size.height).max(1.);
                let matrix = camera.projection_matrix(aspect) * view;
                if let Some(selection) = box_selection
                    && let Some(start) = selection.start
                {
                    let a = start.min(selection.current);
                    let b = start.max(selection.current);
                    // A tinted marquee with a crisp accent outline.
                    let origin = point(px(a.x), px(a.y));
                    let extent = size(px(b.x - a.x), px(b.y - a.y));
                    window.paint_quad(
                        fill(
                            Bounds::new(origin, extent),
                            crate::ui::tokens::tint(t.accent, 0.08),
                        )
                        .border_widths(px(1.))
                        .border_color(crate::ui::tokens::hex(t.accent)),
                    );
                }
                // Faces read as a translucent tint with a fine border, edges
                // as solid strokes with small end caps, vertices as dots: the
                // marker size follows the component, so a large face
                // selection never turns into a field of beads. Everything is
                // clipped to what the camera sees (`clip_highlight`), so no
                // piece of an outline draws over the geometry hiding it.
                if let Some(overlay) = model_overlay.as_ref() {
                    crate::edit_tools::overlay::paint_under(overlay, matrix, bounds, window);
                }
                if let Some(highlight) = highlight.as_ref() {
                    let projector = crate::sketch::overlay::Projector { matrix, bounds };
                    if edit_mode == EditMode::Face {
                        let fills: Vec<Vec<Point<Pixels>>> = highlight
                            .fills
                            .iter()
                            .filter_map(|face| face.iter().map(|p| projector.point(*p)).collect())
                            .collect();
                        // Components select in the theme accent, like objects
                        // and B-rep faces: one selection colour in every mode.
                        let tint = crate::sketch::overlay::ink(t.accent, face_wash);
                        crate::sketch::overlay::fill_polygons(window, &fills, tint);
                        // The visible parts of cut faces, as one non-zero
                        // fill, whatever their winding.
                        let pieces: Vec<Vec<Point<Pixels>>> = highlight
                            .pieces
                            .iter()
                            .filter_map(|piece| piece.iter().map(|p| projector.point(*p)).collect())
                            .collect();
                        crate::cad_tools::overlay::fill_union(window, &pieces, tint);
                    }
                    let runs: Vec<Vec<Point<Pixels>>> = highlight
                        .runs
                        .iter()
                        .flat_map(|run| projector.polyline(run))
                        .collect();
                    let (width, marker) = match edit_mode {
                        EditMode::Face => (face_outline, 0.),
                        EditMode::Edge => (2.5, 5.),
                        _ if edit_mode.is_component() => (2., 7.),
                        _ => (2., 0.),
                    };
                    crate::sketch::overlay::stroke_runs(
                        window,
                        &runs,
                        width,
                        crate::sketch::overlay::ink(t.accent, 1.),
                    );
                    if marker > 0. {
                        // Round handles with a dark rim, the same shape as
                        // the cage's unselected dots.
                        for p in highlight.markers.iter().filter_map(|p| projector.point(*p)) {
                            crate::sketch::overlay::dot(
                                window,
                                p,
                                marker + 2.,
                                crate::sketch::overlay::ink(0x000000, 0.55),
                            );
                            crate::sketch::overlay::dot(
                                window,
                                p,
                                marker,
                                crate::sketch::overlay::ink(t.accent, 1.),
                            );
                        }
                    }
                }
                if let Some(measurements) = painted_measurements.as_ref() {
                    paint_measurements(measurements, matrix, bounds, t, window, cx);
                }
                if let Some(overlay) = sketch_overlay.as_ref() {
                    crate::sketch::overlay::paint(overlay, matrix, bounds, window, cx);
                }
                if let Some(overlay) = tool_overlay.as_ref() {
                    crate::cad_tools::overlay::paint(overlay, matrix, bounds, window, cx);
                }
                crate::viewport_lights::paint(
                    &light_glyphs,
                    &camera,
                    view,
                    matrix,
                    bounds,
                    t,
                    rendered_view,
                    window,
                    cx,
                );
                if let Some(overlay) = model_overlay.as_ref() {
                    crate::edit_tools::overlay::paint_over(overlay, matrix, bounds, window, cx);
                }
                if let Some(overlay) = sculpt_overlay.as_ref() {
                    crate::sculpt::overlay::paint(overlay, matrix, bounds, window, cx);
                }
                if let Some(center) = &geometry
                    && tool != Tool::Select
                {
                    let depth = if camera.orthographic {
                        camera.distance
                    } else {
                        -view.transform_point3(*center).z
                    };
                    let length = depth.max(0.001) * 0.105;
                    if let Some(origin) = project(*center, matrix, bounds) {
                        for (i, color) in t.axis.into_iter().enumerate() {
                            let active = axis
                                .is_some_and(|a| if constraint.plane { a != i } else { a == i });
                            if transforming
                                && active
                                && let Some(guide) =
                                    guide_line(*center, gizmo_basis.col(i), matrix, bounds)
                            {
                                line(window, &guide, color, 1.);
                            }
                            if tool == Tool::Rotate {
                                let ring =
                                    rotation_ring(*center, gizmo_basis, i, length, matrix, bounds);
                                line(
                                    window,
                                    &ring,
                                    if active { ACTIVE_AXIS } else { color },
                                    if active { 2.8 } else { 1.8 },
                                );
                            } else if let Some(end) =
                                project(*center + gizmo_basis.col(i) * length, matrix, bounds)
                            {
                                line(
                                    window,
                                    &[origin, end],
                                    if active { ACTIVE_AXIS } else { color },
                                    2.3,
                                );
                                if tool == Tool::Move {
                                    let direction = (mouse_point(end) - mouse_point(origin))
                                        .normalize_or_zero();
                                    let side = Vec2::new(-direction.y, direction.x);
                                    let tip = mouse_point(end);
                                    let arrow = [
                                        tip - direction * 9. + side * 4.,
                                        tip,
                                        tip - direction * 9. - side * 4.,
                                    ]
                                    .map(|p| point(px(p.x), px(p.y)));
                                    line(window, &arrow, color, 2.3);
                                } else {
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            end - point(px(3.), px(3.)),
                                            size(px(6.), px(6.)),
                                        ),
                                        rgb(color),
                                    ));
                                }
                            }
                        }
                        window.paint_quad(fill(
                            Bounds::new(origin - point(px(3.), px(3.)), size(px(6.), px(6.))),
                            rgb(PIVOT),
                        ));
                    }
                }
                // The endpoint buttons use these same projected world axes.
                let origin = point(
                    bounds.right() - px(GIZMO_RIGHT + GIZMO_SIZE * 0.5),
                    bounds.origin.y + px(GIZMO_TOP + GIZMO_SIZE * 0.5),
                );
                let mut axes: Vec<_> = [Vec3::X, Vec3::Y, Vec3::Z]
                    .into_iter()
                    .map(|vector| view.transform_vector3(vector))
                    .zip(t.axis)
                    .collect();
                axes.sort_by(|a, b| a.0.z.total_cmp(&b.0.z));
                for (screen, color) in axes {
                    let end = origin + point(px(screen.x * GIZMO_ARM), px(-screen.y * GIZMO_ARM));
                    line(
                        window,
                        &[origin, end],
                        color,
                        if screen.z < 0. { 1.5 } else { 2. },
                    );
                }
            },
        )
        .size_full();
        // Floating controls, measurements and operation readouts are composed
        // over this element by `ui::hud`.
        let mut viewport = div()
            .id("model-viewport")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(rgb(t.sunken))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_scroll(cx.listener(|s, event: &ScrollEvent, _, cx| {
                s.scroll_wheel(event, cx);
            }))
            .child(canvas)
            .child(self.orientation_gizmo(cx));
        if self.frame.is_none() {
            let error = self.render_error.is_some();
            viewport = viewport.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(10.))
                    .p(px(24.))
                    .text_center()
                    .text_size(px(12.))
                    .line_height(px(18.))
                    .text_color(rgb(if error { t.danger } else { t.text_muted }))
                    .child(crate::ui::assets::icon(
                        if error {
                            crate::ui::assets::Icon::Error
                        } else {
                            crate::ui::assets::Icon::Device
                        },
                        20.,
                        if error { t.danger } else { t.text_faint },
                    ))
                    .child(
                        div().max_w(px(420.)).child(
                            self.render_error
                                .clone()
                                .unwrap_or_else(|| "Preparing the GPU viewport…".into()),
                        ),
                    ),
            );
        }
        viewport.into_any_element()
    }

    pub(crate) fn scroll_wheel(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        if self.model_scroll(event, cx) {
            cx.stop_propagation();
            return;
        }
        if self.navigation_blocked() {
            self.trackpad_gesture = TrackpadGesture::default();
            return;
        }
        let event = self.trackpad_gesture.event(event);
        if navigate_scroll(
            &mut self.scene.camera,
            &event,
            f32::from(self.bounds.get().size.height),
        ) {
            self.pacing.begin_motion();
            self.invalidate(false, cx);
        }
        cx.stop_propagation();
    }

    pub(crate) fn magnify(
        &mut self,
        position: Point<Pixels>,
        magnification: f32,
        cx: &mut Context<Self>,
    ) {
        if self.navigation_blocked() || !self.bounds.get().contains(&position) {
            return;
        }
        let before = self.scene.camera;
        // Spreading fingers zooms in; exponential scaling composes smoothly
        // across small updates without snapping to wheel-sized steps.
        self.scene.camera.zoom(magnification * 100.);
        if self.scene.camera != before {
            self.pacing.begin_motion();
            self.invalidate(false, cx);
        }
    }

    pub(crate) fn navigation_blocked(&self) -> bool {
        self.updates.open
            || self.updates.restart_pending
            || self.transform_drag.is_some()
            || self.shading_pie.is_some()
            || self.preview_open
            || self.help_open
            || self.palette_open
            || self.theme_picker.is_some()
            || self.stl_dialog.is_some()
    }

    pub(crate) fn mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut event = event.clone();
        undo_ctrl_remap(&mut event.button, &mut event.modifiers, self.held_modifiers);
        let event = &event;
        if self.updates.open || self.updates.restart_pending {
            cx.stop_propagation();
            return;
        }
        if self.stl_dialog.is_some() {
            cx.stop_propagation();
            return;
        }
        if self.theme_picker.is_some() {
            self.cancel_theme(cx);
            self.return_focus(window, cx);
            cx.stop_propagation();
            return;
        }
        if self.preview_open {
            self.preview_open = false;
            self.settle_field(cx);
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if let Some(pie) = self.shading_pie.as_mut() {
            match event.button {
                MouseButton::Left => {
                    pie.pointer_moved(mouse_point(event.position));
                    if let Some(mode) = pie.hovered {
                        self.execute(crate::app::Command::SetMode(mode), window, cx);
                    } else {
                        self.close_shading_pie(cx);
                    }
                }
                MouseButton::Right => self.close_shading_pie(cx),
                _ => {}
            }
            cx.stop_propagation();
            return;
        }
        window.focus(&self.focus, cx);
        self.last_mouse = mouse_point(event.position);
        if !self.settle_field(cx) {
            // This click would apply the tool without the value being typed.
            if event.button == MouseButton::Left && !event.modifiers.alt {
                return;
            }
            self.active_field = None;
        }
        if self.draw_mouse_down(event, window, cx) {
            return;
        }
        if self.sculpt_mouse_down(event, window, cx) {
            return;
        }
        if let Some(selection) = self.box_select.as_mut() {
            if event.button == MouseButton::Left {
                selection.start = Some(self.last_mouse);
                selection.current = self.last_mouse;
                selection.extend = event.modifiers.shift;
                selection.subtract = crate::gesture_modifier(event.modifiers);
            } else {
                self.box_select = None;
            }
            cx.notify();
            return;
        }
        if self.transform_drag.is_some() {
            self.finish_transform(event.button == MouseButton::Right, cx);
            return;
        }
        if self.cad_tool_mouse_down(event, window, cx) {
            return;
        }
        if self.model_mouse_down(event, window, cx) {
            return;
        }
        if event.button != MouseButton::Left || event.modifiers.alt {
            self.navigation = Some((
                event.button,
                NavigationMode::from_modifiers(event.modifiers),
            ));
            return;
        }
        let bounds = self.bounds.get();
        let aspect = f32::from(bounds.size.width) / f32::from(bounds.size.height).max(1.);
        let matrix = self.scene.camera.projection_matrix(aspect) * self.scene.camera.view_matrix();
        if self.tool != Tool::Select
            && !event.modifiers.shift
            && let Some(center) = self.selection_center()
            && let Some(origin) = project(center, matrix, bounds)
        {
            let depth = if self.scene.camera.orthographic {
                self.scene.camera.distance
            } else {
                -self.scene.camera.view_matrix().transform_point3(center).z
            };
            let length = depth.max(0.001) * 0.105;
            let axis = (0..3)
                .filter_map(|axis| {
                    let distance = if self.tool == Tool::Rotate {
                        rotation_ring(center, glam::Mat3::IDENTITY, axis, length, matrix, bounds)
                            .windows(2)
                            .map(|p| {
                                segment_distance(
                                    self.last_mouse,
                                    mouse_point(p[0]),
                                    mouse_point(p[1]),
                                )
                            })
                            .fold(f32::INFINITY, f32::min)
                    } else {
                        project(
                            center + glam::Mat3::IDENTITY.col(axis) * length,
                            matrix,
                            bounds,
                        )
                        .map(|end| {
                            segment_distance(self.last_mouse, mouse_point(origin), mouse_point(end))
                        })
                        .unwrap_or(f32::INFINITY)
                    };
                    (distance < 8.).then_some((axis, distance))
                })
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(axis, _)| axis);
            if axis.is_some() {
                self.start_transform(self.tool, axis, false, cx);
                return;
            }
        }
        if self.sketch_object_mouse_down(event, window, cx) {
            return;
        }
        let uv = (self.last_mouse - mouse_point(bounds.origin))
            / Vec2::new(bounds.size.width.into(), bounds.size.height.into());
        let previous = (self.selected, self.component_vertices());
        let surface = |s: &Self| {
            s.visibility_query()
                .nearest(s.scene.camera.ray(uv, aspect))
                .filter(|hit| s.scene.object(hit.object).is_some_and(|o| o.selectable))
                .map(|hit| (hit.object, supersolid_core::MeshElement::Face(hit.face)))
        };
        let component = if self.edit_mode.is_component() {
            self.pick_edit_component(bounds, surface)
        } else if let Some(light) = crate::viewport_lights::pick(
            &self.scene,
            &self.selected_ids(),
            self.settings.mode == RenderMode::Rendered,
            matrix,
            bounds,
            self.last_mouse,
        ) {
            // Light icons sit in front of surfaces, as overlays.
            Some((light, None))
        } else {
            surface(self).map(|(id, _)| (id, None))
        };
        if let Some((id, element)) = component {
            if self.edit_mode.is_component() {
                let mut elements = if event.modifiers.shift && self.selected == Some(id) {
                    self.component_elements()
                } else {
                    Default::default()
                };
                if self.selected != Some(id) {
                    self.select_objects_keep_edit(id);
                }
                // The cage of a mesh can be picked once the mesh is active.
                let element = element.or_else(|| self.pick_cage_element(self.last_mouse));
                if let Some(element) = element {
                    if !elements.insert(element) {
                        elements.remove(&element);
                    }
                    self.set_clicked(elements, element);
                } else {
                    self.set_components(elements);
                }
                self.status = self.component_summary();
            } else {
                let mut ids = if event.modifiers.shift {
                    self.selected_ids()
                } else {
                    Default::default()
                };
                if !ids.insert(id) {
                    ids.remove(&id);
                }
                self.select_objects(ids, Some(id));
                self.status = self.objects_summary();
            }
        } else if !event.modifiers.shift {
            self.clear_components();
            if self.edit_mode == EditMode::Object {
                self.select_objects(Default::default(), None);
            }
        }
        if !event.modifiers.shift
            && previous == (self.selected, self.component_vertices())
            && self.tool != Tool::Select
        {
            self.start_transform(self.tool, None, false, cx);
        }
        self.invalidate(false, cx);
    }

    /// The component under the pointer in Edit mode and the object it belongs
    /// to. A mesh with viewport modifiers is picked on its cage: the tools
    /// change the base mesh, and an index into the evaluated surface names
    /// some other part of it. For such a mesh that is not the active one yet
    /// there is only the object, with no component.
    fn pick_edit_component(
        &self,
        bounds: Bounds<Pixels>,
        surface: impl Fn(&Self) -> Option<(u64, supersolid_core::MeshElement)>,
    ) -> Option<(u64, Option<supersolid_core::MeshElement>)> {
        // The active cage first: it may reach outside the surface it shapes.
        let active = self.selected.filter(|_| self.cage_overlay_active());
        if let Some(id) = active
            && let Some(element) = self.pick_cage_element(self.last_mouse)
        {
            return Some((id, Some(element)));
        }
        let (id, element) = if self.edit_mode == EditMode::Face {
            surface(self)?
        } else {
            let (id, edge) = pick_component(
                &self.scene,
                self.visibility_query(),
                self.edit_mode,
                self.last_mouse,
                bounds,
            )?;
            (
                id,
                if self.edit_mode == EditMode::Vertex {
                    supersolid_core::MeshElement::Vertex(edge[0])
                } else {
                    supersolid_core::MeshElement::Edge(edge)
                },
            )
        };
        if Some(id) == active {
            return None;
        }
        let caged = crate::edit_tools::cage::has_viewport_modifiers(&self.scene, id);
        Some((id, (!caged).then_some(element)))
    }

    pub(crate) fn mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.updates.open || self.updates.restart_pending {
            cx.stop_propagation();
            return;
        }
        if self.stl_dialog.is_some() {
            cx.stop_propagation();
            return;
        }
        let position = mouse_point(event.position);
        // While a button is down, macOS sends the last motion again and again
        // with the modifiers it had then. Only a pointer that moved knows
        // which are held now.
        if event.pressed_button.is_none() || position != self.last_mouse {
            self.held_modifiers = event.modifiers;
        }
        let event = &MouseMoveEvent {
            modifiers: self.held_modifiers,
            ..event.clone()
        };
        if self.preview_open {
            cx.stop_propagation();
            return;
        }
        if let Some(pie) = self.shading_pie.as_mut() {
            if pie.pointer_moved(position) {
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            // The release never arrived, so this motion is not a drag.
            self.finish_pointer_drag(cx);
        }
        self.model_mouse_move(position, cx);
        if self.sculpt_mouse_move(event, cx) {
            self.last_mouse = position;
            return;
        }
        if self.draw_mouse_move(event, cx) {
            self.last_mouse = position;
            return;
        }
        if self.cad_tool_mouse_move(event, cx) {
            self.last_mouse = position;
            return;
        }
        if let Some(selection) = self.box_select.as_mut() {
            selection.current = position;
            self.last_mouse = position;
            cx.notify();
            return;
        }
        if self.transform_drag.is_some() {
            let snapping = crate::gesture_modifier(event.modifiers);
            self.update_transform(position, event.modifiers.shift, snapping, cx);
        } else if let Some((button, mode)) = self.navigation {
            if event.pressed_button != Some(button) {
                self.navigation = None;
            } else {
                let delta = position - self.last_mouse;
                mode.apply(
                    &mut self.scene.camera,
                    delta,
                    f32::from(self.bounds.get().size.height),
                );
                self.invalidate(false, cx);
            }
        }
        self.last_mouse = position;
    }

    /// Pointer motion anywhere outside the viewport. The viewport's own
    /// handler hears nothing there, and a drag that stopped at the edge
    /// would jump by the whole detour when the pointer came back.
    fn mouse_moved_outside(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.navigation.is_some()
            || self.transform_drag.is_some()
            || self.box_select.is_some_and(|b| b.start.is_some())
        {
            self.mouse_move(event, window, cx);
        }
    }

    /// A button release anywhere, in the window or out of it: the viewport's
    /// drags end with the button that began them.
    fn drag_released(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        let mut event = event.clone();
        undo_ctrl_remap(&mut event.button, &mut event.modifiers, self.held_modifiers);
        if event.button == MouseButton::Left {
            self.finish_pointer_drag(cx);
        }
        if self.navigation.is_some_and(|(b, _)| b == event.button) {
            self.navigation = None;
        }
    }

    /// End a gizmo drag or a box selection whose button has come up. A value
    /// the transform refuses cannot wait for a correction with nothing held,
    /// so the drag is cancelled and says why.
    fn finish_pointer_drag(&mut self, cx: &mut Context<Self>) {
        if self.transform_drag.as_ref().is_some_and(|d| !d.modal) {
            self.finish_transform(false, cx);
            if self.transform_drag.is_some() {
                let reason = std::mem::take(&mut self.status);
                self.finish_transform(true, cx);
                self.status = format!("Cancelled · {reason}");
            }
        }
        if self.box_select.is_some_and(|b| b.start.is_some()) {
            self.finish_box_select(cx);
        }
    }

    /// A left button release for every tool that acts on one.
    pub(crate) fn mouse_released(
        &mut self,
        event: &MouseUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut event = event.clone();
        undo_ctrl_remap(&mut event.button, &mut event.modifiers, self.held_modifiers);
        if event.button != MouseButton::Left {
            return;
        }
        self.draw_mouse_up(&event, cx);
        self.cad_tool_mouse_up(&event, cx);
        self.model_mouse_up(&event, cx);
        self.sculpt_mouse_up(&event, cx);
        self.finish_pointer_drag(cx);
        self.navigation = None;
    }

    /// A modifier key went down or up. Snapping follows at once: a click with
    /// a still pointer commits what is on screen.
    pub(crate) fn modifiers_changed(&mut self, modifiers: Modifiers, cx: &mut Context<Self>) {
        let before = std::mem::replace(&mut self.held_modifiers, modifiers);
        if (before.control, before.platform) == (modifiers.control, modifiers.platform) {
            return;
        }
        if self.transform_drag.is_some() {
            let snapping = crate::gesture_modifier(modifiers);
            self.update_transform(self.last_mouse, modifiers.shift, snapping, cx);
        } else if self.is_drawing() {
            self.place_draw_pointer();
            cx.notify();
        }
    }
}

/// Preserve subpixel trackpad motion; wheel notches keep their existing zoom speed.
fn navigate_scroll(camera: &mut supersolid_core::Camera, event: &ScrollEvent, height: f32) -> bool {
    let delta = mouse_point(event.delta.pixel_delta(px(18.)));
    if !delta.is_finite() || delta == Vec2::ZERO {
        return false;
    }
    let before = *camera;
    if event.modifiers.control || event.modifiers.platform {
        camera.zoom(delta.y * 0.24);
    } else if event.modifiers.shift {
        camera.pan_in_viewport(delta, height);
    } else if event.delta.precise() || event.modifiers.alt {
        camera.orbit(delta * if event.delta.precise() { 0.6 } else { 1. });
    } else {
        camera.zoom(delta.y * 0.24);
    }
    *camera != before
}

/// GPUI 0.3 takes CoreVideo surfaces as objc2 handles; the renderer publishes
/// `core-video` crate handles to the same `CVPixelBuffer` objects.
#[cfg(target_os = "macos")]
fn gpui_surface(
    surface: &core_video::pixel_buffer::CVPixelBuffer,
) -> objc2_core_foundation::CFRetained<objc2_core_video::CVPixelBuffer> {
    use core_foundation::base::TCFType;
    let raw = std::ptr::NonNull::new(
        surface.as_concrete_TypeRef() as *mut objc2_core_video::CVPixelBuffer
    )
    .expect("a published native frame owns a pixel buffer");
    // SAFETY: `raw` is a live CVPixelBuffer kept alive by `surface`. Retaining
    // it gives GPUI its own reference, released when the handle drops.
    unsafe { objc2_core_foundation::CFRetained::retain(raw) }
}

fn segment_distance(p: Vec2, a: Vec2, b: Vec2) -> f32 {
    let segment = b - a;
    let t = ((p - a).dot(segment) / segment.length_squared().max(0.001)).clamp(0., 1.);
    p.distance(a + segment * t)
}

#[cfg(test)]
mod input_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measurement_bounds_handle_empty_flat_and_invalid_points() {
        assert_eq!(WorldBounds::from_points([]), None);
        assert_eq!(WorldBounds::from_points([Vec3::splat(f32::NAN)]), None);
        let bounds = WorldBounds::from_points([
            Vec3::new(-3., 4., 0.),
            Vec3::new(2., -1., 0.),
            Vec3::splat(f32::INFINITY),
        ])
        .unwrap();
        assert_eq!(bounds.min, Vec3::new(-3., -1., 0.));
        assert_eq!(bounds.dimensions(), Vec3::new(5., 5., 0.));
    }

    #[test]
    fn measurement_bounds_include_parent_rotation_and_negative_scale() {
        let mut scene = supersolid_core::Scene::empty();
        let parent = scene.add_empty("Assembly").unwrap();
        let child = scene.add(supersolid_core::Primitive::Cube);
        scene.set_parent(child, Some(parent), false).unwrap();
        scene.object_mut(parent).unwrap().transform.translation = Vec3::new(10., 20., 30.);
        scene.object_mut(parent).unwrap().transform.rotation.z = std::f32::consts::FRAC_PI_2;
        scene.object_mut(child).unwrap().transform.scale = Vec3::new(-2., 3., 4.);
        let values = measure_selection(&scene, &[child].into(), &BTreeSet::new(), EditMode::Object);
        let bounds = values.bounds.unwrap();
        assert!((bounds.dimensions() - Vec3::new(6., 4., 8.)).length() < 0.00001);
        assert!(((bounds.min + bounds.max) * 0.5 - Vec3::new(10., 20., 30.)).length() < 0.00001);
        scene.object_mut(parent).unwrap().visible = false;
        assert!(
            measure_selection(&scene, &[child].into(), &BTreeSet::new(), EditMode::Object)
                .bounds
                .is_none()
        );
    }

    #[test]
    fn measurement_bounds_combine_objects_and_limit_component_selection() {
        use supersolid_core::MeshElement;
        let mut scene = supersolid_core::Scene::empty();
        let left = scene.add(supersolid_core::Primitive::Cube);
        let right = scene.add(supersolid_core::Primitive::Cube);
        scene.object_mut(right).unwrap().transform.translation.x = 6.;
        let values = measure_selection(
            &scene,
            &[left, right].into(),
            &BTreeSet::new(),
            EditMode::Object,
        );
        assert_eq!(values.bounds.unwrap().dimensions(), Vec3::new(8., 2., 2.));
        let values = measure_selection(
            &scene,
            &[left].into(),
            &[MeshElement::Edge([0, 1])].into(),
            EditMode::Edge,
        );
        assert_eq!(values.bounds.unwrap().dimensions(), Vec3::new(2., 0., 0.));
        assert!(
            measure_selection(&scene, &[left].into(), &BTreeSet::new(), EditMode::Vertex)
                .bounds
                .is_none()
        );
    }

    #[test]
    fn measurement_edge_totals_use_world_lengths_and_count_each_edge_once() {
        use supersolid_core::MeshElement;
        let mut scene = supersolid_core::Scene::empty();
        let id = scene.add(supersolid_core::Primitive::Cube);
        scene.object_mut(id).unwrap().transform.scale = Vec3::new(-2., 3., 4.);
        scene.object_mut(id).unwrap().transform.rotation.z = 0.37;
        let components = [
            MeshElement::Edge([0, 1]),
            MeshElement::Edge([1, 0]),
            MeshElement::Edge([1, 2]),
            MeshElement::Edge([0, 999]),
        ]
        .into();
        let values = measure_selection(&scene, &[id].into(), &components, EditMode::Edge);
        assert_eq!(values.edge_count, 2);
        assert!((values.edge_length - 10.).abs() < 0.00001);
        assert_eq!(values.edges.len(), 2);
    }

    #[test]
    fn measurement_labels_are_bounded_while_edge_totals_are_complete() {
        let mut scene = supersolid_core::Scene::empty();
        let id = scene.add(supersolid_core::Primitive::Sphere);
        let edges = scene.object_mesh(id).unwrap().edges();
        let expected: f64 = edges
            .iter()
            .map(|[a, b]| {
                let mesh = scene.object_mesh(id).unwrap();
                mesh.positions[*a as usize]
                    .as_dvec3()
                    .distance(mesh.positions[*b as usize].as_dvec3())
            })
            .sum();
        let components = edges
            .iter()
            .copied()
            .map(supersolid_core::MeshElement::Edge)
            .collect();
        let values = measure_selection(&scene, &[id].into(), &components, EditMode::Edge);
        assert!(values.edge_count > 12);
        assert_eq!(values.edge_count, edges.len());
        assert_eq!(values.edges.len(), 12);
        assert!((values.edge_length - expected).abs() < 0.00001);
    }

    #[test]
    fn measurement_values_preserve_small_lengths_and_trim_padding() {
        assert_eq!(measurement_value(0.), "0");
        assert_eq!(measurement_value(12.500), "12.5");
        assert_eq!(measurement_value(100.), "100");
        assert_eq!(measurement_value(0.00001), "1.000e-5");
        assert_eq!(measurement_value(1_000_000.), "1.000e6");
    }

    #[test]
    fn named_views_cover_both_sides_of_every_axis() {
        use std::f32::consts::{FRAC_PI_2, PI};
        for (yaw, pitch, label) in [
            (0., 0., "Front · Ortho"),
            (PI, 0., "Back · Ortho"),
            (FRAC_PI_2, 0., "Right · Ortho"),
            (-FRAC_PI_2, 0., "Left · Ortho"),
            (0., FRAC_PI_2, "Top · Ortho"),
            (0., -FRAC_PI_2, "Bottom · Ortho"),
        ] {
            let camera = supersolid_core::Camera {
                yaw,
                pitch,
                orthographic: true,
                ..Default::default()
            };
            assert_eq!(camera_view_label(camera), label);
        }
        assert_eq!(
            camera_view_label(supersolid_core::Camera::default()),
            "User perspective"
        );
    }

    #[test]
    fn component_picking_targets_vertices_and_polygon_edges() {
        let mut scene = supersolid_core::Scene::empty();
        let id = scene.add(supersolid_core::Primitive::Cube);
        scene.camera.target = Vec3::ZERO;
        scene.camera.yaw = 0.;
        scene.camera.pitch = 0.;
        scene.camera.distance = 6.;
        let bounds = Bounds::new(point(px(50.), px(30.)), size(px(800.), px(600.)));
        let query = supersolid_core::SurfaceQuery::new(&scene);
        for orthographic in [false, true] {
            scene.camera.orthographic = orthographic;
            let matrix = scene.camera.projection_matrix(800. / 600.) * scene.camera.view_matrix();
            let point_at = |p| mouse_point(project(p, matrix, bounds).unwrap());
            let vertex = pick_component(
                &scene,
                &query,
                EditMode::Vertex,
                point_at(Vec3::new(1., 1., 1.)),
                bounds,
            )
            .unwrap();
            assert_eq!(vertex.0, id);
            assert_eq!(
                scene.object_mesh(id).unwrap().positions[vertex.1[0] as usize],
                Vec3::ONE
            );
            let edge = pick_component(
                &scene,
                &query,
                EditMode::Edge,
                point_at(Vec3::new(0., 1., 1.)),
                bounds,
            )
            .unwrap();
            assert_eq!(edge.0, id);
            assert!(edge.1.iter().all(|i| {
                let p = scene.object_mesh(id).unwrap().positions[*i as usize];
                p.y == 1. && p.z == 1.
            }));
            assert!(
                pick_component(
                    &scene,
                    &query,
                    EditMode::Edge,
                    point_at(Vec3::new(0., 0., 1.)),
                    bounds
                )
                .is_none(),
                "triangulation diagonal must not be selectable"
            );
            assert!(pick_component(&scene, &query, EditMode::Vertex, Vec2::ZERO, bounds).is_none());
        }
        scene.object_mut(id).unwrap().selectable = false;
        assert!(
            pick_component(
                &scene,
                &query,
                EditMode::Vertex,
                Vec2::new(450., 330.),
                bounds
            )
            .is_none()
        );
    }

    #[test]
    fn component_visibility_handles_occlusion_and_locked_objects_in_both_projections() {
        let mut scene = supersolid_core::Scene::empty();
        let cube = scene.add(supersolid_core::Primitive::Cube);
        scene.camera.target = Vec3::ZERO;
        scene.camera.yaw = 0.;
        scene.camera.pitch = 0.;
        scene.camera.distance = 6.;
        scene.object_mut(cube).unwrap().selectable = false;
        for orthographic in [false, true] {
            scene.camera.orthographic = orthographic;
            assert!(visible_point(&scene, Vec3::new(0., 0., 1.)));
            assert!(!visible_point(&scene, Vec3::new(0., 0., -1.)));
            assert!(!visible_point(&scene, Vec3::new(0., 0., 8.)));
        }
        scene.object_mut(cube).unwrap().visible = false;
        assert!(visible_point(&scene, Vec3::new(0., 0., -1.)));
    }

    /// A whole-torus face selection partly behind a sphere: no outline
    /// piece or filled face lands behind the sphere, the outline still runs
    /// up to its edge, and the visibility work stays a few rays per face.
    #[test]
    fn component_highlight_clips_outlines_at_occluders() {
        let mut scene = supersolid_core::Scene::empty();
        let torus = scene.add(supersolid_core::Primitive::Torus);
        let sphere = scene.add(supersolid_core::Primitive::Sphere);
        {
            let object = scene.object_mut(sphere).unwrap();
            object.transform.translation = Vec3::new(0.7, -0.2, 1.4);
            object.transform.scale = Vec3::splat(0.55);
        }
        scene.camera.target = Vec3::ZERO;
        scene.camera.yaw = 0.3;
        scene.camera.pitch = 0.45;
        scene.camera.distance = 5.;
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
        let query = supersolid_core::SurfaceQuery::new(&scene);
        let faces = scene.object_mesh(torus).unwrap().faces.len();
        assert_eq!(faces, 768);
        let elements: BTreeSet<_> = (0..faces).map(supersolid_core::MeshElement::Face).collect();
        let start = std::time::Instant::now();
        let (highlight, rays) = clip_highlight(&scene, &query, bounds, Some(torus), &elements, &[]);
        let elapsed = start.elapsed();
        eprintln!(
            "clip_highlight: {faces} faces, {rays} rays, {} runs, {} fills, {} pieces, {elapsed:?}",
            highlight.runs.len(),
            highlight.fills.len(),
            highlight.pieces.len()
        );
        assert!(rays < faces * 6, "{rays} rays for {faces} faces");
        assert!(
            !highlight.pieces.is_empty(),
            "no face cut by the sphere was tinted"
        );
        assert!(!highlight.runs.is_empty() && highlight.fills.len() < faces);
        // What the sphere alone hides.
        let mut alone = scene.clone();
        alone.object_mut(torus).unwrap().visible = false;
        let behind_sphere = supersolid_core::SurfaceQuery::new(&alone);
        let hidden = |p: Vec3| !visible_in_query(scene.camera, &behind_sphere, p);
        for run in &highlight.runs {
            for pair in run.windows(2) {
                for k in 1..4 {
                    let p = pair[0].lerp(pair[1], k as f32 / 4.);
                    assert!(!hidden(p), "outline drawn behind the sphere at {p}");
                }
            }
        }
        for piece in &highlight.pieces {
            let centre = piece.iter().sum::<Vec3>() / piece.len() as f32;
            assert!(
                !hidden(centre),
                "cut face tinted behind the sphere at {centre}"
            );
        }
        for face in &highlight.fills {
            for p in face {
                assert!(
                    !hidden(*p),
                    "face filled behind the sphere at {p}: full query says {}",
                    visible_in_query(scene.camera, &query, *p)
                );
            }
        }
        // The outline is clipped at the sphere, not dropped near it: some
        // piece ends within a few pixels of the sphere's silhouette.
        let aspect = 1200. / 800.;
        let matrix = scene.camera.projection_matrix(aspect) * scene.camera.view_matrix();
        let center = mouse_point(project(Vec3::new(0.7, -0.2, 1.4), matrix, bounds).unwrap());
        let rim = mouse_point(
            project(
                Vec3::new(0.7, -0.2, 1.4)
                    + scene.camera.view_matrix().inverse().x_axis.truncate() * 0.55,
                matrix,
                bounds,
            )
            .unwrap(),
        );
        let radius = center.distance(rim);
        let touching = highlight.runs.iter().flatten().any(|p| {
            let s = mouse_point(project(*p, matrix, bounds).unwrap());
            (s.distance(center) - radius).abs() < 4.
        });
        assert!(touching, "no outline reaches the sphere's silhouette");
    }

    fn scroll(delta: gpui::ScrollDelta, modifiers: gpui::Modifiers) -> ScrollEvent {
        ScrollEvent {
            delta,
            modifiers,
            ..Default::default()
        }
    }

    #[test]
    fn control_drag_zooms_and_shift_drag_pans_without_changing_orientation() {
        let before = supersolid_core::Camera::default();
        let mut zoomed = before;
        NavigationMode::from_modifiers(gpui::Modifiers {
            control: true,
            ..Default::default()
        })
        .apply(&mut zoomed, Vec2::new(0., -40.), 600.);
        assert!(zoomed.distance < before.distance);
        assert_eq!(zoomed.target, before.target);
        assert_eq!((zoomed.yaw, zoomed.pitch), (before.yaw, before.pitch));
        let mut panned = before;
        NavigationMode::from_modifiers(gpui::Modifiers {
            shift: true,
            ..Default::default()
        })
        .apply(&mut panned, Vec2::new(20., 40.), 600.);
        assert_ne!(panned.target, before.target);
        assert_eq!(panned.distance, before.distance);
        assert_eq!((panned.yaw, panned.pitch), (before.yaw, before.pitch));
    }

    #[test]
    fn trackpad_orbits_both_axes_and_preserves_fractional_motion() {
        let mut camera = supersolid_core::Camera::default();
        let before = camera;
        let event = scroll(
            gpui::ScrollDelta::Pixels(point(px(0.25), px(0.5))),
            Default::default(),
        );
        assert!(navigate_scroll(&mut camera, &event, 600.));
        assert!(camera.yaw < before.yaw && camera.pitch > before.pitch);
        assert_eq!(camera.distance, before.distance);
        assert_eq!(camera.target, before.target);
        let mut batched = before;
        let mut incremental = before;
        for _ in 0..100 {
            navigate_scroll(&mut incremental, &event, 600.);
        }
        navigate_scroll(
            &mut batched,
            &scroll(
                gpui::ScrollDelta::Pixels(point(px(25.), px(50.))),
                Default::default(),
            ),
            600.,
        );
        assert!((incremental.yaw - batched.yaw).abs() < 0.00001);
        assert!((incremental.pitch - batched.pitch).abs() < 0.00001);
    }

    #[test]
    fn modifiers_pan_and_zoom_without_orbiting_and_wheels_still_zoom() {
        let before = supersolid_core::Camera::default();
        let pixels = gpui::ScrollDelta::Pixels(point(px(4.), px(8.)));
        let mut camera = before;
        navigate_scroll(
            &mut camera,
            &scroll(
                pixels,
                gpui::Modifiers {
                    shift: true,
                    ..Default::default()
                },
            ),
            600.,
        );
        assert_ne!(camera.target, before.target);
        assert_eq!(camera.yaw, before.yaw);
        assert_eq!(camera.distance, before.distance);
        for (delta, modifiers) in [
            (
                pixels,
                gpui::Modifiers {
                    control: true,
                    ..Default::default()
                },
            ),
            (
                pixels,
                gpui::Modifiers {
                    platform: true,
                    ..Default::default()
                },
            ),
            (
                gpui::ScrollDelta::Lines(point(0., 1.)),
                gpui::Modifiers::default(),
            ),
        ] {
            let mut camera = before;
            navigate_scroll(&mut camera, &scroll(delta, modifiers), 600.);
            assert!(camera.distance < before.distance);
            assert_eq!(camera.target, before.target);
            assert_eq!(camera.yaw, before.yaw);
        }
        let mut camera = before;
        for delta in [Vec2::ZERO, Vec2::new(f32::NAN, 1.)] {
            assert!(!navigate_scroll(
                &mut camera,
                &scroll(
                    gpui::ScrollDelta::Pixels(point(px(delta.x), px(delta.y))),
                    Default::default()
                ),
                600.
            ));
            assert_eq!(camera, before);
        }
    }

    #[test]
    fn momentum_keeps_pan_after_shift_release_and_next_gesture_resets() {
        let mut gesture = TrackpadGesture::default();
        let mut event = scroll(
            gpui::ScrollDelta::Pixels(point(px(1.), px(2.))),
            gpui::Modifiers {
                shift: true,
                ..Default::default()
            },
        );
        event.touch_phase = gpui::TouchPhase::Started;
        assert!(gesture.event(&event).modifiers.shift);
        event.touch_phase = gpui::TouchPhase::Ended;
        event.modifiers.shift = false;
        assert!(gesture.event(&event).modifiers.shift);
        event.touch_phase = gpui::TouchPhase::Moved;
        assert!(gesture.event(&event).modifiers.shift);
        event.touch_phase = gpui::TouchPhase::Started;
        assert!(!gesture.event(&event).modifiers.shift);
        // Modifiers can still change mode while fingers remain on the pad.
        event.touch_phase = gpui::TouchPhase::Moved;
        event.modifiers.control = true;
        assert!(gesture.event(&event).modifiers.control);
    }

    #[test]
    fn modelling_modes_use_backing_pixels_and_keep_path_tracing_budget() {
        let viewport = size(px(1010.), px(696.));
        for mode in [
            RenderMode::Wireframe,
            RenderMode::Solid,
            RenderMode::MaterialPreview,
        ] {
            assert_eq!(render_dimensions(viewport, 1., mode), (1010, 696));
            assert_eq!(render_dimensions(viewport, 2., mode), (2020, 1392));
        }
        assert_eq!(
            render_dimensions(viewport, 2., RenderMode::Rendered),
            (1010, 696)
        );
    }

    #[test]
    fn oversized_viewports_keep_their_aspect_with_even_bounded_dimensions() {
        for (width, height) in [(3000., 500.), (800., 2000.), (4000., 3000.)] {
            let (w, h) =
                render_dimensions(size(px(width), px(height)), 2., RenderMode::MaterialPreview);
            assert!(w <= 2560 && h <= 1600 && w % 2 == 0 && h % 2 == 0);
            let scale = (2560. / (width * 2.)).min(1600. / (height * 2.));
            assert!((w as f32 - width * 2. * scale).abs() < 2.01);
            assert!((h as f32 - height * 2. * scale).abs() < 2.01);
        }
    }

    #[test]
    fn fractional_backing_sizes_cover_the_viewport_and_align_nv12() {
        assert_eq!(
            render_dimensions(size(px(1001.), px(751.)), 1., RenderMode::Solid),
            (1002, 752)
        );
        assert_eq!(
            render_dimensions(size(px(501.25), px(375.75)), 2., RenderMode::Solid),
            (1004, 752)
        );
        assert_eq!(
            render_dimensions(size(px(500.), px(300.)), f32::NAN, RenderMode::Solid),
            (500, 300)
        );
        assert_eq!(
            render_dimensions(size(px(0.), px(0.)), 2., RenderMode::Solid),
            (2, 2)
        );
    }

    #[test]
    fn projection_rejects_behind_camera_and_matches_ray() {
        let camera = supersolid_core::Camera::default();
        let bounds = Bounds::new(point(px(200.), px(100.)), size(px(800.), px(600.)));
        let matrix = camera.projection_matrix(4. / 3.) * camera.view_matrix();
        let ray = camera.ray(Vec2::new(0.3, 0.7), 4. / 3.);
        let p = project(ray.origin + ray.direction * 5., matrix, bounds).unwrap();
        assert!((f32::from(p.x) - 440.).abs() < 0.01);
        assert!((f32::from(p.y) - 520.).abs() < 0.01);
        assert!(project(ray.origin - ray.direction, matrix, bounds).is_none());
    }

    /// The guide runs from one side of the view to the other through the
    /// object, though one end of the axis is behind the camera.
    #[test]
    fn axis_guides_cross_the_view_from_any_side() {
        let bounds = Bounds::new(point(px(200.), px(100.)), size(px(800.), px(600.)));
        let edge = |p: Point<Pixels>| {
            let (x, y) = (f32::from(p.x), f32::from(p.y));
            (x - 200.).abs().min((x - 1000.).abs()) < 0.01
                || (y - 100.).abs().min((y - 700.).abs()) < 0.01
        };
        for orthographic in [false, true] {
            let camera = supersolid_core::Camera {
                orthographic,
                ..Default::default()
            };
            let matrix = camera.projection_matrix(4. / 3.) * camera.view_matrix();
            let center = Vec3::new(0.4, 0.2, -0.3);
            let at = mouse_point(project(center, matrix, bounds).unwrap());
            for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
                let ends = guide_line(center, axis, matrix, bounds).unwrap();
                let [a, b] = ends.map(mouse_point);
                assert!(
                    ends.into_iter().all(edge) || a.distance(b) > 40.,
                    "{ends:?}"
                );
                assert!(segment_distance(at, a, b) < 0.05, "{axis}: {a} {b} {at}");
            }
        }
        // Looking down an axis there is no line to draw.
        let front = supersolid_core::Camera {
            yaw: 0.,
            pitch: 0.,
            orthographic: true,
            ..Default::default()
        };
        let matrix = front.projection_matrix(4. / 3.) * front.view_matrix();
        assert!(guide_line(Vec3::ZERO, Vec3::Z, matrix, bounds).is_none());
        assert!(guide_line(Vec3::ZERO, Vec3::X, matrix, bounds).is_some());
    }

    /// Orbiting with everything selected clips every outline again on each
    /// frame, so the work must not grow with the selection.
    #[test]
    fn outlines_of_many_selected_objects_cost_a_bounded_number_of_rays() {
        let mut scene = supersolid_core::Scene::empty();
        let ids: Vec<u64> = (0..100)
            .map(|i| {
                let id = scene.add(supersolid_core::Primitive::Sphere);
                scene.object_mut(id).unwrap().transform.translation =
                    Vec3::new((i % 10) as f32 * 3., 0., (i / 10) as f32 * 3.);
                id
            })
            .collect();
        scene
            .camera
            .frame_in_viewport(Vec3::new(13.5, 0., 13.5), 20., 1.5);
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.)));
        let query = supersolid_core::SurfaceQuery::new(&scene);
        let clip = |others: &[u64]| {
            let outlines = outlines(&scene, others);
            clip_highlight(&scene, &query, bounds, None, &BTreeSet::new(), &outlines)
        };
        let (few, rays) = clip(&ids[..2]);
        let edges = scene.object_mesh(ids[0]).unwrap().display_edges().len();
        assert!(rays > edges, "two spheres are outlined edge by edge");
        assert!(few.runs.len() > 12 * 2);
        let (many, rays) = clip(&ids);
        assert!(rays < OUTLINE_EDGES * 4, "{rays} rays");
        // Every object is still marked, by the twelve edges of its box.
        assert_eq!(many.runs.len(), 12 * ids.len());
        // Simple shapes keep their edges in a large selection.
        let cube = scene.add(supersolid_core::Primitive::Cube);
        let share = OUTLINE_EDGES / 200;
        assert!(matches!(
            outline(&scene.mesh_instance(cube).unwrap(), share),
            Some(Outline::Edges(edges)) if edges.len() == 12
        ));
    }

    #[test]
    fn a_frame_from_before_a_resize_keeps_its_shape() {
        let bounds = Bounds::new(point(px(10.), px(20.)), size(px(600.), px(400.)));
        assert_eq!(frame_bounds(1202, 800, bounds), bounds);
        // The window was wider: the frame is cut evenly at both sides.
        let placed = frame_bounds(1600, 800, bounds);
        assert_eq!(placed.size, size(px(800.), px(400.)));
        assert_eq!(placed.center(), bounds.center());
    }
}
