//! The Nodes tab: a node graph on a pannable, zoomable canvas. It edits
//! either the selected material's shader graph or the graph of the
//! selected mesh's geometry nodes modifier, picked by the Shader and
//! Geometry switch in the tab's toolbar. Both use the same canvas: the
//! [`EditorKind`] hooks hold the few things that differ.
//!
//! Node geometry is computed in canvas units (logical pixels at 100% zoom)
//! by [`layout`]. Drawing and hit testing both use it, so all pointer
//! handling lives on the canvas: drag nodes by their header, drag from a
//! socket to connect (from a linked input to re-route or detach), drag a
//! value to scrub it or click to type, drag empty space to box select.
//! Shift+A, right click or typing opens search; X or Delete removes, ⌘D
//! duplicates, H collapses, Home frames the graph. Scroll pans; pinch,
//! the mouse wheel or ⌘ scroll zooms.
use super::arrange::{self, GRID};
use super::wires::{self, Route};
use super::{ColorTarget, color_popover, preview_image, swatch};
use crate::app::Studio;
use crate::text_entry::{self, EntryKind, Erase};
use crate::theme::Colors;
use crate::ui::assets::{Icon, icon};
use crate::ui::components::*;
use crate::ui::dock::{self, DockTab, pointer_capture};
use crate::ui::tokens::*;
use gpui::{prelude::*, *};
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};
use supersolid_core::Material;
use supersolid_core::geometry_nodes::{GeoNodeKind, GeometryGraph, GeometryPreset};
use supersolid_core::shader_graph::{
    self as sg, Category, Fallback, GraphIssue, GraphKind, GraphNode, Link, NodeGraph, NodeKind,
    OPENPBR_GROUPS, OPENPBR_INPUTS, RampInterpolation, RampStop, ShaderGraph, SocketDef,
    SocketType, Value,
};

const HEADER: f32 = 28.;
const ROW: f32 = 22.;
const PAD: f32 = 6.;
const INSET: f32 = 8.;
const PREVIEW: f32 = 64.;
const SURFACE_PREVIEW: f32 = 100.;
const RAMP: f32 = 36.;
const MIN_ZOOM: f32 = 0.25;
const MAX_ZOOM: f32 = 2.;
/// Search shows at most this many results.
const RESULTS: usize = 7;
const MINIMAP_W: f32 = 168.;
const MINIMAP_H: f32 = 104.;
/// Pointer reach for wires and reroute points, in screen pixels.
const WIRE_REACH: f32 = 6.;
const REROUTE_REACH: f32 = 8.;

/// Header tint of each node category. One table serves shader and geometry
/// graphs, so a category reads the same in both: inputs grey, textures
/// orange, colour yellow, vectors blue, converters slate, shaders green,
/// geometry teal, primitives sky, outputs red.
pub(crate) fn category_color(category: Category) -> u32 {
    match category {
        Category::Input => 0xaab2bf,
        Category::Texture => 0xe08a52,
        Category::Color => 0xe3c35a,
        Category::Vector => 0x6b8ff0,
        Category::Converter | Category::Utilities => 0x7d8ca6,
        Category::Shader => 0x5fcf75,
        Category::Geometry | Category::Mesh | Category::Point | Category::Instances => 0x2ec4b0,
        Category::Primitive => 0x3ab0e0,
        Category::Output => 0xf06a6f,
    }
}

/// Socket and wire colour of each value type, the same in every graph.
pub(crate) fn socket_color(ty: SocketType) -> u32 {
    match ty {
        SocketType::Float => 0xa8adb6,
        SocketType::Integer => 0x5c9a6a,
        SocketType::Boolean => 0xd88ca8,
        SocketType::Vector => 0x6b8ff0,
        SocketType::Color => 0xe3c35a,
        SocketType::Shader => 0x5fcf75,
        SocketType::Geometry => 0x2ec4b0,
    }
}

/// `over` laid on `base` at `amount` (0–1), as an opaque colour.
pub(crate) fn blend(base: u32, over: u32, amount: f32) -> u32 {
    let channel = |shift: u32| {
        let a = ((base >> shift) & 0xff) as f32;
        let b = ((over >> shift) & 0xff) as f32;
        ((a + (b - a) * amount).round().clamp(0., 255.) as u32) << shift
    };
    channel(16) | channel(8) | channel(0)
}

/// Which graph the canvas edits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Domain {
    /// The selected object's material.
    #[default]
    Shader,
    /// The selected mesh's geometry nodes modifier.
    Geometry,
}

/// The graph on the canvas, so a new graph is framed once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GraphKey {
    Material(u64),
    /// Object and modifier index.
    Modifier(u64, usize),
}

/// A node kind the canvas can draw and edit. Shader and geometry graphs
/// share every editor behaviour; these hooks hold what differs between
/// them.
pub(crate) trait EditorKind: GraphKind + 'static {
    /// Nodes carry unique names that scripts and agents address them by.
    const NAMED: bool = false;
    /// The graph of this kind the canvas edits, if any.
    fn graph(s: &Studio) -> Option<&NodeGraph<Self>>;
    /// Change graph `key`; `record` starts an undo step. Returns whether the
    /// graph changed.
    fn edit_at(
        s: &mut Studio,
        key: GraphKey,
        record: bool,
        cx: &mut Context<Studio>,
        edit: impl FnOnce(&mut NodeGraph<Self>),
    ) -> bool;
    /// Change the graph on the canvas, like `edit_at`.
    fn edit(
        s: &mut Studio,
        record: bool,
        cx: &mut Context<Studio>,
        edit: impl FnOnce(&mut NodeGraph<Self>),
    ) -> bool {
        s.node_target()
            .is_some_and(|key| Self::edit_at(s, key, record, cx, edit))
    }
    /// Problems to mark on the nodes they belong to.
    fn issues(s: &Studio, graph: &NodeGraph<Self>) -> Vec<GraphIssue>;
    /// The graph's output: never deleted or offered by search, and the
    /// rightmost column when arranging.
    fn is_output(&self) -> bool;
    /// Width in canvas units.
    fn width(&self) -> f32 {
        if self.compact() {
            166.
        } else if self.previews() {
            184.
        } else {
            170.
        }
    }
    fn preview_height(&self) -> f32 {
        PREVIEW
    }
    /// The stops of a color ramp edited on the node.
    fn ramp(&self) -> Option<(&[RampStop], RampInterpolation)> {
        None
    }
    fn ramp_mut(&mut self) -> Option<(&mut Vec<RampStop>, RampInterpolation)> {
        None
    }
    /// Groups the node folds its inputs into (the OpenPBR lobes).
    fn groups(&self) -> &'static [&'static str] {
        &[]
    }
    /// The object the node reads, for nodes that read one (Object Info).
    fn object(&self) -> Option<Option<u64>> {
        None
    }
    fn set_object(&mut self, _object: Option<u64>) {}
}

impl EditorKind for NodeKind {
    fn graph(s: &Studio) -> Option<&ShaderGraph> {
        s.authoring_graph()
    }
    fn edit_at(
        s: &mut Studio,
        key: GraphKey,
        record: bool,
        cx: &mut Context<Studio>,
        edit: impl FnOnce(&mut ShaderGraph),
    ) -> bool {
        match key {
            GraphKey::Material(id) => s.edit_graph(id, record, cx, |graph, _| edit(graph)),
            GraphKey::Modifier(..) => false,
        }
    }
    fn issues(_: &Studio, graph: &ShaderGraph) -> Vec<GraphIssue> {
        graph.issues()
    }
    fn is_output(&self) -> bool {
        matches!(self, NodeKind::MaterialOutput)
    }
    fn width(&self) -> f32 {
        match self {
            NodeKind::OpenPbrSurface => 224.,
            NodeKind::ColorRamp { .. } => 212.,
            NodeKind::MaterialOutput => 140.,
            kind if kind.compact() => 166.,
            kind if kind.previews() => 184.,
            _ => 170.,
        }
    }
    fn preview_height(&self) -> f32 {
        if matches!(self, NodeKind::OpenPbrSurface) {
            SURFACE_PREVIEW
        } else {
            PREVIEW
        }
    }
    fn ramp(&self) -> Option<(&[RampStop], RampInterpolation)> {
        match self {
            NodeKind::ColorRamp {
                stops,
                interpolation,
            } => Some((stops, *interpolation)),
            _ => None,
        }
    }
    fn ramp_mut(&mut self) -> Option<(&mut Vec<RampStop>, RampInterpolation)> {
        match self {
            NodeKind::ColorRamp {
                stops,
                interpolation,
            } => Some((stops, *interpolation)),
            _ => None,
        }
    }
    fn groups(&self) -> &'static [&'static str] {
        if matches!(self, NodeKind::OpenPbrSurface) {
            OPENPBR_GROUPS
        } else {
            &[]
        }
    }
}

impl EditorKind for GeoNodeKind {
    const NAMED: bool = true;
    fn graph(s: &Studio) -> Option<&GeometryGraph> {
        s.geometry_graph()
    }
    fn edit_at(
        s: &mut Studio,
        key: GraphKey,
        record: bool,
        cx: &mut Context<Studio>,
        edit: impl FnOnce(&mut GeometryGraph),
    ) -> bool {
        match key {
            GraphKey::Modifier(object, index) => {
                s.edit_geometry_graph((object, index), record, cx, edit)
            }
            GraphKey::Material(_) => false,
        }
    }
    fn issues(s: &Studio, graph: &GeometryGraph) -> Vec<GraphIssue> {
        let mut issues = graph.structure_issues();
        if let Some(message) = s.geometry_issue() {
            // Evaluation errors read "Node 'Name': what went wrong".
            let node = message
                .strip_prefix("Node '")
                .and_then(|rest| rest.split_once("': "))
                .and_then(|(name, _)| {
                    graph
                        .nodes
                        .iter()
                        .find(|node| supersolid_core::geometry_nodes::display_name(node) == name)
                })
                .map(|node| node.id);
            issues.push(GraphIssue { node, message });
        }
        issues
    }
    fn is_output(&self) -> bool {
        matches!(self, GeoNodeKind::GroupOutput)
    }
    fn width(&self) -> f32 {
        if self.compact() { 150. } else { 176. }
    }
    fn object(&self) -> Option<Option<u64>> {
        match self {
            GeoNodeKind::ObjectInfo { object, .. } => Some(*object),
            _ => None,
        }
    }
    fn set_object(&mut self, chosen: Option<u64>) {
        if let GeoNodeKind::ObjectInfo { object, .. } = self {
            *object = chosen;
        }
    }
}

/// Call a `Studio` method generic over the node kind of the graph on the
/// canvas.
macro_rules! per_domain {
    ($s:expr, $method:ident($($arg:expr),* $(,)?)) => {
        match $s.material_editor.nodes.domain {
            Domain::Shader => $s.$method::<NodeKind>($($arg),*),
            Domain::Geometry => $s.$method::<GeoNodeKind>($($arg),*),
        }
    };
}

/// A number that scrubs or takes typed input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ValueTarget {
    Input {
        node: u32,
        input: &'static str,
        component: Option<usize>,
    },
    /// An unlinked OpenPBR input: the material's own field.
    Material(&'static str),
    RampPosition {
        node: u32,
        stop: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Hit {
    Output(u32, &'static str),
    Input(u32, &'static str),
    Collapse(u32),
    /// The preview switch at the right of a previewing node's header.
    Preview(u32),
    Header(u32),
    Value(ValueTarget),
    Color(ColorTarget),
    Option(u32, usize),
    /// A boolean input's check box.
    Toggle(u32, &'static str),
    /// The object picker of a node that reads an object.
    Object(u32),
    Group(u32, &'static str),
    RampBar(u32, f32),
    RampAdd(u32),
    RampRemove(u32),
    Body(u32),
    /// The wire of the link at this index in the graph's links.
    Wire(usize),
    /// Reroute point `.1` of the link at index `.0`.
    Reroute(usize, usize),
    Empty,
}

pub(crate) enum Drag {
    Pan {
        last: [f32; 2],
    },
    Move {
        start: [f32; 2],
        origins: Vec<(u32, [f32; 2])>,
        /// The drag's undo step is recorded: its first change made one.
        recorded: bool,
    },
    Box {
        start: [f32; 2],
        current: [f32; 2],
        additive: bool,
    },
    /// `anchor` is the fixed end: an output when `from_output`. `detached`
    /// is the input whose link this drag re-routes.
    Link {
        anchor: (u32, &'static str),
        from_output: bool,
        detached: Option<(u32, &'static str)>,
        current: [f32; 2],
    },
    Scrub {
        target: ValueTarget,
        start_x: f32,
        start: f32,
        recorded: bool,
        moved: bool,
    },
    RampStop {
        node: u32,
        stop: usize,
        recorded: bool,
    },
    /// Moving reroute point `index` of `link`.
    Reroute {
        link: Link,
        index: usize,
        recorded: bool,
    },
}

impl Drag {
    fn recorded(&mut self) -> Option<&mut bool> {
        match self {
            Self::Move { recorded, .. }
            | Self::Scrub { recorded, .. }
            | Self::RampStop { recorded, .. }
            | Self::Reroute { recorded, .. } => Some(recorded),
            Self::Pan { .. } | Self::Box { .. } | Self::Link { .. } => None,
        }
    }
}

/// A wire's route on the canvas, in canvas units.
pub(crate) struct RoutedWire {
    pub(crate) link: Link,
    pub(crate) ty: SocketType,
    pub(crate) route: Route,
}

/// Wire routes, kept until the layout or the links change.
#[derive(Default)]
pub(crate) struct RouteCache {
    key: u64,
    wires: Rc<Vec<RoutedWire>>,
}

pub(crate) struct Search {
    pub(crate) query: String,
    pub(crate) index: usize,
    /// Where the new node goes, in canvas units.
    pub(crate) at: [f32; 2],
    /// Where the popover opens, in canvas-local pixels.
    pub(crate) screen: [f32; 2],
    /// Connect the new node to this socket (`true` when it is an output).
    pub(crate) connect: Option<((u32, &'static str), bool)>,
}

pub(crate) struct OptionMenu {
    pub(crate) node: u32,
    /// The setting it chooses: an index into the node's options, or None
    /// for the object picker.
    pub(crate) option: Option<usize>,
    pub(crate) screen: [f32; 2],
}

/// A value being typed on the canvas.
pub(crate) struct Typing {
    /// The graph the value is in. The canvas may show another by the time
    /// the text is entered.
    pub(crate) graph: GraphKey,
    pub(crate) target: ValueTarget,
    pub(crate) text: String,
    /// The text the field opened with; entering it changes nothing.
    initial: String,
    /// The value is an angle, which the canvas shows with its degree sign.
    degrees: bool,
    /// The whole text is selected, so typing replaces it.
    pub(crate) selected: bool,
}

impl Typing {
    fn new(graph: GraphKey, target: ValueTarget, value: Option<f32>, degrees: bool) -> Self {
        // The shortest text that reads back as the same value: a rounded
        // one would change it.
        let text = value.map(|v| v.to_string()).unwrap_or_default();
        Self {
            graph,
            target,
            initial: text.clone(),
            text,
            degrees,
            selected: true,
        }
    }

    /// Edit the text by one key, as the inspector's fields do.
    fn key(&mut self, event: &KeyDownEvent, cx: &mut App) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        match key {
            "a" if crate::command_modifier(mods) => self.selected = true,
            "c" if crate::command_modifier(mods) => {
                cx.write_to_clipboard(ClipboardItem::new_string(self.text.clone()));
            }
            "v" if crate::command_modifier(mods) => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.insert(&text);
                }
            }
            "backspace" | "delete" => {
                let erase = if key == "delete" {
                    Erase::Delete
                } else if cfg!(target_os = "macos") && mods.platform {
                    Erase::ToStart
                } else if mods.alt || (cfg!(not(target_os = "macos")) && mods.control) {
                    Erase::PreviousWord
                } else {
                    Erase::Backspace
                };
                text_entry::erase(&mut self.text, &mut self.selected, erase);
            }
            _ => {
                if !mods.platform
                    && !mods.control
                    && let Some(text) = &event.keystroke.key_char
                {
                    self.insert(text);
                }
            }
        }
    }

    fn insert(&mut self, text: &str) {
        // Refused input leaves the text as it was.
        let _ = text_entry::insert(
            &mut self.text,
            &mut self.selected,
            text,
            EntryKind::Expression,
        );
    }

    /// The typed number: plain, with an exponent, or arithmetic. An angle
    /// also takes the units angles take elsewhere.
    fn value(&self) -> Option<f32> {
        let text = self.text.trim().replace('\u{2212}', "-");
        text.parse::<f32>()
            .ok()
            .or_else(|| crate::transform::numeric_value(&text))
            .or_else(|| {
                let angle = || crate::props::parse_degrees(&text);
                self.degrees.then(angle).flatten()
            })
            .filter(|value| value.is_finite())
    }
}

/// What the current previews were rendered from.
pub(crate) struct Previewed {
    pub(crate) material: u64,
    pub(crate) revision: u64,
    pub(crate) graph: ShaderGraph,
    pub(crate) surface: Material,
}

pub(crate) struct NodeView {
    pub(crate) focus: FocusHandle,
    pub(crate) pan: [f32; 2],
    pub(crate) zoom: f32,
    pub(crate) selected: Vec<u32>,
    pub(crate) drag: Option<Drag>,
    pub(crate) search: Option<Search>,
    pub(crate) menu: Option<OptionMenu>,
    pub(crate) typing: Option<Typing>,
    /// OpenPBR groups whose open state differs from the default (only Base
    /// starts open).
    pub(crate) toggled_groups: HashSet<(u32, &'static str)>,
    /// The selected stop of each color ramp.
    pub(crate) ramp_stop: HashMap<u32, usize>,
    pub(crate) bounds: Rc<Cell<Bounds<Pixels>>>,
    pub(crate) framed_for: Option<GraphKey>,
    pub(crate) needs_frame: bool,
    pub(crate) previews: HashMap<u32, Arc<RenderImage>>,
    pub(crate) previewed: Option<Previewed>,
    pub(crate) preview_request: u64,
    /// The last pointer position over the canvas, canvas-local.
    pub(crate) pointer: [f32; 2],
    pub(crate) hover: Hit,
    pub(crate) minimap: bool,
    /// The minimap's bounds and its mapping: graph origin, scale, offset.
    pub(crate) minimap_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub(crate) minimap_map: Rc<Cell<[f32; 5]>>,
    /// Where the material menu opened, while it is open.
    pub(crate) materials: Option<Point<Pixels>>,
    /// The wire under the pointer and the clicked wire, highlighted.
    pub(crate) hover_wire: Option<Link>,
    pub(crate) selected_wire: Option<Link>,
    pub(crate) routes: RefCell<RouteCache>,
    pub(crate) domain: Domain,
    /// The geometry nodes modifier last opened from the stack, as (object,
    /// index); see `Studio::geometry_target`.
    pub(crate) geometry: Option<(u64, usize)>,
}

impl NodeView {
    pub(crate) fn new(cx: &mut Context<Studio>) -> Self {
        Self {
            focus: cx.focus_handle(),
            pan: [40., 40.],
            zoom: 1.,
            selected: Vec::new(),
            drag: None,
            search: None,
            menu: None,
            typing: None,
            toggled_groups: HashSet::new(),
            ramp_stop: HashMap::new(),
            bounds: Rc::new(Cell::new(Bounds::default())),
            framed_for: None,
            needs_frame: true,
            previews: HashMap::new(),
            previewed: None,
            preview_request: 0,
            pointer: [0.; 2],
            hover: Hit::Empty,
            minimap: true,
            minimap_bounds: Rc::new(Cell::new(Bounds::default())),
            minimap_map: Rc::new(Cell::new([0., 0., 1., 0., 0.])),
            materials: None,
            hover_wire: None,
            selected_wire: None,
            routes: RefCell::new(RouteCache::default()),
            domain: Domain::Shader,
            geometry: None,
        }
    }

    fn to_graph(&self, local: [f32; 2]) -> [f32; 2] {
        [
            (local[0] - self.pan[0]) / self.zoom,
            (local[1] - self.pan[1]) / self.zoom,
        ]
    }

    fn to_local(&self, graph: [f32; 2]) -> [f32; 2] {
        [
            self.pan[0] + graph[0] * self.zoom,
            self.pan[1] + graph[1] * self.zoom,
        ]
    }

    fn local(&self, position: Point<Pixels>) -> [f32; 2] {
        let bounds = self.bounds.get();
        [
            f32::from(position.x - bounds.left()),
            f32::from(position.y - bounds.top()),
        ]
    }

    fn window(&self, local: [f32; 2]) -> Point<Pixels> {
        let bounds = self.bounds.get();
        point(bounds.left() + px(local[0]), bounds.top() + px(local[1]))
    }

    /// Forget the graphs of a project that closed. How the canvas is set up
    /// stays.
    pub(crate) fn forget_project(&mut self) {
        self.selected.clear();
        self.drag = None;
        self.search = None;
        self.menu = None;
        self.typing = None;
        self.materials = None;
        self.toggled_groups.clear();
        self.ramp_stop.clear();
        self.framed_for = None;
        self.needs_frame = true;
        self.previews.clear();
        self.previewed = None;
        self.preview_request += 1;
        self.hover = Hit::Empty;
        self.hover_wire = None;
        self.selected_wire = None;
        self.geometry = None;
    }

    pub(crate) fn group_open(&self, node: u32, group: &'static str) -> bool {
        (group == "Base") != self.toggled_groups.contains(&(node, group))
    }
}

#[derive(Clone, Copy)]
enum RowKind {
    Output(SocketDef),
    Option(usize),
    /// The object picker.
    Object,
    Preview,
    RampBar,
    RampStop,
    Input(&'static SocketDef),
    /// A vector constant: a label line and three fields.
    Vector(&'static SocketDef),
    Group(&'static str),
}

#[derive(Clone, Copy)]
struct Row {
    kind: RowKind,
    y: f32,
    h: f32,
}

struct Layout {
    width: f32,
    height: f32,
    rows: Vec<Row>,
}

fn unlinked_vector_constant<K: EditorKind>(
    graph: &NodeGraph<K>,
    node: &GraphNode<K>,
    def: &SocketDef,
) -> bool {
    def.ty == SocketType::Vector
        && matches!(def.fallback, Fallback::Value(_))
        && graph.link_into(node.id, def.name).is_none()
}

fn layout<K: EditorKind>(view: &NodeView, graph: &NodeGraph<K>, node: &GraphNode<K>) -> Layout {
    let width = node.kind.width();
    let mut rows = Vec::new();
    if node.collapsed {
        return Layout {
            width,
            height: HEADER,
            rows,
        };
    }
    let mut y = HEADER + PAD;
    let mut push = |rows: &mut Vec<Row>, kind, h| {
        rows.push(Row { kind, y, h });
        y += h;
    };
    for def in graph.outputs_of(node).iter() {
        if node.kind.output_visible(def.name) {
            push(&mut rows, RowKind::Output(*def), ROW);
        }
    }
    for index in 0..node.kind.options().len() {
        push(&mut rows, RowKind::Option(index), ROW + 2.);
    }
    if node.kind.object().is_some() {
        push(&mut rows, RowKind::Object, ROW + 2.);
    }
    if node.kind.ramp().is_some() {
        push(&mut rows, RowKind::RampBar, RAMP);
        push(&mut rows, RowKind::RampStop, ROW + 2.);
    }
    if node.preview && node.kind.previews() {
        push(&mut rows, RowKind::Preview, node.kind.preview_height() + 6.);
    }
    let groups = node.kind.groups();
    if !groups.is_empty() {
        for group in groups {
            push(&mut rows, RowKind::Group(group), ROW);
            if view.group_open(node.id, group) {
                for def in node
                    .kind
                    .inputs()
                    .iter()
                    .filter(|d| d.group == Some(*group))
                {
                    push(&mut rows, RowKind::Input(def), ROW);
                }
            }
        }
    } else {
        for def in node.kind.inputs() {
            if !node.kind.input_visible(def.name) {
                continue;
            }
            if unlinked_vector_constant(graph, node, def) {
                push(&mut rows, RowKind::Vector(def), ROW * 2.);
            } else {
                push(&mut rows, RowKind::Input(def), ROW);
            }
        }
    }
    Layout {
        width,
        height: y + PAD - 2.,
        rows,
    }
}

/// A socket's center in canvas units, or None when it is hidden.
fn socket_at<K: EditorKind>(
    view: &NodeView,
    graph: &NodeGraph<K>,
    node: &GraphNode<K>,
    name: &str,
    output: bool,
) -> Option<[f32; 2]> {
    let layout = layout(view, graph, node);
    let y = if node.collapsed {
        HEADER / 2.
    } else if output {
        let row = layout
            .rows
            .iter()
            .find(|row| matches!(row.kind, RowKind::Output(def) if def.name == name))?;
        row.y + ROW / 2.
    } else {
        let def = node.input_def(name)?;
        match layout.rows.iter().find(
            |row| matches!(row.kind, RowKind::Input(d) | RowKind::Vector(d) if d.name == name),
        ) {
            Some(row) => row.y + ROW / 2.,
            None => {
                let group = def.group?;
                let row = layout
                    .rows
                    .iter()
                    .find(|row| matches!(row.kind, RowKind::Group(g) if g == group))?;
                row.y + ROW / 2.
            }
        }
    };
    let x = if output { layout.width } else { 0. };
    Some([node.position[0] + x, node.position[1] + y])
}

/// A link's type and its two socket centres.
type WireEnds = (SocketType, [f32; 2], [f32; 2]);

/// Every wire's route, reused while the layout, links and reroute points
/// stay the same.
pub(crate) fn wire_routes<K: EditorKind>(
    view: &NodeView,
    graph: &NodeGraph<K>,
) -> Rc<Vec<RoutedWire>> {
    let rects: Vec<[f32; 4]> = graph
        .nodes
        .iter()
        .map(|node| {
            let l = layout(view, graph, node);
            [node.position[0], node.position[1], l.width, l.height]
        })
        .collect();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for v in rects.iter().flatten() {
        v.to_bits().hash(&mut hasher);
    }
    let ends: Vec<Option<WireEnds>> = graph
        .links
        .iter()
        .map(|link| {
            link.hash(&mut hasher);
            let from = graph.node(link.from)?;
            let to = graph.node(link.to)?;
            let ty = graph.output_def(from, &link.output)?.ty;
            let a = socket_at(view, graph, from, &link.output, true)?;
            let b = socket_at(view, graph, to, &link.input, false)?;
            for v in a.iter().chain(&b) {
                v.to_bits().hash(&mut hasher);
            }
            Some((ty, a, b))
        })
        .collect();
    for reroute in &graph.reroutes {
        reroute.link.hash(&mut hasher);
        for v in reroute.points.iter().flatten() {
            v.to_bits().hash(&mut hasher);
        }
    }
    let key = hasher.finish();
    {
        let cache = view.routes.borrow();
        if cache.key == key {
            return cache.wires.clone();
        }
    }
    let node_index = |id: u32| graph.nodes.iter().position(|n| n.id == id);
    let routed: Vec<RoutedWire> = graph
        .links
        .iter()
        .zip(ends)
        .filter_map(|(link, ends)| {
            let (ty, a, b) = ends?;
            let skip: Vec<usize> = [node_index(link.from), node_index(link.to)]
                .into_iter()
                .flatten()
                .collect();
            Some(RoutedWire {
                link: link.clone(),
                ty,
                route: wires::route(a, b, graph.reroute_points(link), &rects, &skip),
            })
        })
        .collect();
    let routed = Rc::new(routed);
    *view.routes.borrow_mut() = RouteCache {
        key,
        wires: routed.clone(),
    };
    routed
}

/// The wire or reroute point at graph point `g`, if any.
fn wire_hit<K: EditorKind>(view: &NodeView, graph: &NodeGraph<K>, g: [f32; 2]) -> Hit {
    let routes = wire_routes(view, graph);
    let index_of = |link: &Link| graph.links.iter().position(|l| l == link);
    let reach = REROUTE_REACH / view.zoom;
    for wire in routes.iter() {
        for (point, at) in wire.route.via.iter().enumerate() {
            let p = wire.route.points[*at];
            if (p[0] - g[0]).hypot(p[1] - g[1]) <= reach
                && let Some(index) = index_of(&wire.link)
            {
                return Hit::Reroute(index, point);
            }
        }
    }
    let nearest = routes
        .iter()
        .filter_map(|wire| Some((wires::distance_to(&wire.route.points, g)?.0, wire)))
        .min_by(|a, b| a.0.total_cmp(&b.0));
    match nearest {
        Some((distance, wire)) if distance <= WIRE_REACH / view.zoom => {
            index_of(&wire.link).map_or(Hit::Empty, Hit::Wire)
        }
        _ => Hit::Empty,
    }
}

/// Nodes back to front: selected nodes draw on top.
fn draw_order<'a, K: EditorKind>(
    view: &NodeView,
    graph: &'a NodeGraph<K>,
) -> Vec<&'a GraphNode<K>> {
    let mut nodes: Vec<&GraphNode<K>> = graph
        .nodes
        .iter()
        .filter(|node| !view.selected.contains(&node.id))
        .collect();
    nodes.extend(
        graph
            .nodes
            .iter()
            .filter(|node| view.selected.contains(&node.id)),
    );
    nodes
}

fn hit_test<K: EditorKind>(view: &NodeView, graph: &NodeGraph<K>, local: [f32; 2]) -> Hit {
    let g = view.to_graph(local);
    let radius = (9. / view.zoom).max(5.);
    let near = |p: [f32; 2]| (p[0] - g[0]).hypot(p[1] - g[1]) <= radius;
    for node in draw_order(view, graph).into_iter().rev() {
        for def in graph.outputs_of(node).iter() {
            if node.kind.output_visible(def.name)
                && socket_at(view, graph, node, def.name, true).is_some_and(near)
            {
                return Hit::Output(node.id, def.name);
            }
        }
        for def in node.kind.inputs() {
            let shown = node.kind.input_visible(def.name)
                && !node.kind.socketless(def.name)
                && (!node.collapsed || graph.link_into(node.id, def.name).is_some());
            if shown && socket_at(view, graph, node, def.name, false).is_some_and(near) {
                // A closed OpenPBR group shows its linked inputs only.
                let in_closed_group = def
                    .group
                    .is_some_and(|group| !view.group_open(node.id, group));
                if !in_closed_group || graph.link_into(node.id, def.name).is_some() {
                    return Hit::Input(node.id, def.name);
                }
            }
        }
        let layout = layout(view, graph, node);
        let x = g[0] - node.position[0];
        let y = g[1] - node.position[1];
        if !(0. ..=layout.width).contains(&x) || !(0. ..=layout.height).contains(&y) {
            continue;
        }
        if y < HEADER {
            return if x < 24. {
                Hit::Collapse(node.id)
            } else if x > layout.width - 26. && node.kind.previews() && !node.collapsed {
                Hit::Preview(node.id)
            } else {
                Hit::Header(node.id)
            };
        }
        let inner = layout.width - 2. * INSET;
        for row in &layout.rows {
            if y < row.y || y >= row.y + row.h {
                continue;
            }
            return match row.kind {
                RowKind::Output(_) | RowKind::Preview => Hit::Body(node.id),
                RowKind::Option(index) => Hit::Option(node.id, index),
                RowKind::Object => Hit::Object(node.id),
                RowKind::Group(group) => Hit::Group(node.id, group),
                RowKind::RampBar => Hit::RampBar(node.id, ((x - INSET) / inner).clamp(0., 1.)),
                RowKind::RampStop => {
                    let stop = view.ramp_stop.get(&node.id).copied().unwrap_or(0);
                    if x < INSET + 40. {
                        Hit::Color(ColorTarget::RampStop {
                            node: node.id,
                            stop,
                        })
                    } else if x > layout.width - INSET - 22. {
                        Hit::RampRemove(node.id)
                    } else if x > layout.width - INSET - 46. {
                        Hit::RampAdd(node.id)
                    } else {
                        Hit::Value(ValueTarget::RampPosition {
                            node: node.id,
                            stop,
                        })
                    }
                }
                RowKind::Input(def) => {
                    if graph.link_into(node.id, def.name).is_some() {
                        Hit::Body(node.id)
                    } else {
                        match (def.fallback, def.ty) {
                            (Fallback::Material, SocketType::Color) => {
                                Hit::Color(ColorTarget::Material(def.name))
                            }
                            (Fallback::Material, SocketType::Float) => {
                                Hit::Value(ValueTarget::Material(def.name))
                            }
                            (Fallback::Value(_), SocketType::Color) => {
                                Hit::Color(ColorTarget::Input {
                                    node: node.id,
                                    input: def.name,
                                })
                            }
                            (Fallback::Value(_), SocketType::Float | SocketType::Integer) => {
                                Hit::Value(ValueTarget::Input {
                                    node: node.id,
                                    input: def.name,
                                    component: None,
                                })
                            }
                            (Fallback::Value(_), SocketType::Boolean) => {
                                Hit::Toggle(node.id, def.name)
                            }
                            _ => Hit::Body(node.id),
                        }
                    }
                }
                RowKind::Vector(def) => {
                    if y < row.y + ROW {
                        Hit::Body(node.id)
                    } else {
                        let third = inner / 3.;
                        let component = (((x - INSET) / third).floor().max(0.) as usize).min(2);
                        Hit::Value(ValueTarget::Input {
                            node: node.id,
                            input: def.name,
                            component: Some(component),
                        })
                    }
                }
            };
        }
        return Hit::Body(node.id);
    }
    wire_hit(view, graph, g)
}

fn value_of<K: EditorKind>(s: &Studio, graph: &NodeGraph<K>, target: ValueTarget) -> Option<f32> {
    match target {
        ValueTarget::Input {
            node,
            input,
            component,
        } => {
            let value = graph.node(node)?.value(input)?;
            Some(match component {
                Some(c) => value.vec3()[c],
                None => value.float(),
            })
        }
        ValueTarget::Material(name) => Some(sg::material_value(s.authoring()?, name)?.float()),
        ValueTarget::RampPosition { node, stop } => {
            Some(graph.node(node)?.kind.ramp()?.0.get(stop)?.position)
        }
    }
}

fn range_of<K: EditorKind>(graph: &NodeGraph<K>, target: ValueTarget) -> (f32, f32) {
    let def = match target {
        ValueTarget::Input { node, input, .. } => graph.node(node).and_then(|n| n.input_def(input)),
        ValueTarget::Material(name) => OPENPBR_INPUTS.iter().find(|d| d.name == name),
        ValueTarget::RampPosition { .. } => return (0., 1.),
    };
    def.map_or((f32::NEG_INFINITY, f32::INFINITY), |d| (d.min, d.max))
}

fn sort_stops(stops: &mut [RampStop]) {
    stops.sort_by(|a, b| a.position.total_cmp(&b.position));
}

fn ramp_color(stops: &[RampStop], interpolation: RampInterpolation, t: f32) -> [f32; 4] {
    let Some(first) = stops.first() else {
        return [0., 0., 0., 1.];
    };
    if t <= first.position {
        return first.color;
    }
    for pair in stops.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        if t <= b.position {
            let span = (b.position - a.position).max(1e-6);
            let mut f = ((t - a.position) / span).clamp(0., 1.);
            match interpolation {
                RampInterpolation::Constant => return a.color,
                RampInterpolation::Ease => f = f * f * (3. - 2. * f),
                RampInterpolation::Linear => {}
            }
            return std::array::from_fn(|i| a.color[i] + (b.color[i] - a.color[i]) * f);
        }
    }
    stops.last().map_or([0., 0., 0., 1.], |s| s.color)
}

/// X, Y and Z marks, as on the inspector's vector fields.
const AXIS_COLORS: [u32; 3] = [0xe5555f, 0x7cc44a, 0x4f8ff0];

/// A short number for narrow vector fields: "2.4", "0", "-1.25".
fn compact_value(value: f32) -> String {
    let text = format!("{value:.2}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    typeset_minus(if text == "-0" { "0" } else { text })
}

fn format_value(value: f32) -> String {
    let text = if value.abs() >= 1000. {
        format!("{value:.0}")
    } else if value.abs() >= 100. {
        format!("{value:.1}")
    } else {
        format!("{value:.3}")
    };
    typeset_minus(&text)
}

/// Images for every visible node preview, rendered on the CPU from the same
/// math as the WGSL library.
pub(crate) fn render_previews(
    graph: &ShaderGraph,
    material: &Material,
) -> Vec<(u32, Arc<RenderImage>)> {
    graph
        .nodes
        .iter()
        .filter(|node| node.preview && node.kind.previews() && !node.collapsed)
        .filter_map(|node| {
            let width = (node.kind.width() - 2. * INSET) * 2.;
            let height = node.kind.preview_height() * 2.;
            let preview = sg::eval::preview(graph, material, node.id, width as u32, height as u32)?;
            Some((node.id, preview_image(&preview)?))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Studio behaviour.

impl Studio {
    /// Replace the material's graph with one built from its values and
    /// image textures.
    pub(crate) fn convert_material_to_nodes(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.authoring_material() else {
            return;
        };
        let converted = self.edit_graph(id, true, cx, |graph, material| {
            *graph = ShaderGraph::from_material(material);
            // The graph replaces the shader, and Glass keeps part of its
            // look in the shader alone.
            material.resolve_glass();
        });
        if !converted {
            return;
        }
        let view = &mut self.material_editor.nodes;
        view.needs_frame = true;
        view.selected.clear();
        self.sync_graph_now(cx);
        self.status = "Material converted to nodes".into();
    }

    pub(crate) fn frame_graph(&mut self, cx: &mut Context<Self>) {
        per_domain!(self, frame_nodes(cx));
    }

    fn frame_nodes<K: EditorKind>(&mut self, cx: &mut Context<Self>) {
        let view = &self.material_editor.nodes;
        let Some(graph) = K::graph(self) else {
            return;
        };
        let size = view.bounds.get().size;
        let (w, h) = (f32::from(size.width), f32::from(size.height));
        let mut lo = [f32::MAX; 2];
        let mut hi = [f32::MIN; 2];
        for node in &graph.nodes {
            let l = layout(view, graph, node);
            lo = [lo[0].min(node.position[0]), lo[1].min(node.position[1])];
            hi = [
                hi[0].max(node.position[0] + l.width),
                hi[1].max(node.position[1] + l.height),
            ];
        }
        let (pan, zoom) = if lo[0] > hi[0] {
            ([w / 2., h / 2.], 1.)
        } else {
            let margin = 24.;
            let (bw, bh) = ((hi[0] - lo[0]).max(1.), (hi[1] - lo[1]).max(1.));
            let zoom = ((w - 2. * margin) / bw)
                .min((h - 2. * margin) / bh)
                .clamp(0.5, 1.);
            (
                [
                    w / 2. - (lo[0] + bw / 2.) * zoom,
                    // Tall graphs start at their top rather than their middle.
                    (h / 2. - (lo[1] + bh / 2.) * zoom).min(margin - lo[1] * zoom),
                ],
                zoom,
            )
        };
        let view = &mut self.material_editor.nodes;
        view.pan = pan;
        view.zoom = zoom;
        cx.notify();
    }

    fn zoom_nodes_at(&mut self, local: [f32; 2], zoom: f32, cx: &mut Context<Self>) {
        let view = &mut self.material_editor.nodes;
        let g = view.to_graph(local);
        view.zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        view.pan = [local[0] - g[0] * view.zoom, local[1] - g[1] * view.zoom];
        cx.notify();
    }

    pub(crate) fn open_node_search(
        &mut self,
        local: [f32; 2],
        query: String,
        connect: Option<((u32, &'static str), bool)>,
        cx: &mut Context<Self>,
    ) {
        let view = &mut self.material_editor.nodes;
        view.search = Some(Search {
            query,
            index: 0,
            at: view.to_graph(local),
            screen: local,
            connect,
        });
        view.menu = None;
        self.material_editor.color = None;
        cx.notify();
    }

    pub(crate) fn add_node<K: EditorKind>(
        &mut self,
        kind: K,
        at: [f32; 2],
        connect: Option<((u32, &'static str), bool)>,
        cx: &mut Context<Self>,
    ) -> Option<u32> {
        if K::graph(self).is_some_and(|g| g.nodes.len() >= sg::MAX_NODES) {
            self.status = format!("Graphs hold at most {} nodes", sg::MAX_NODES);
            return None;
        }
        let mut added = None;
        let changed = K::edit(self, true, cx, |graph| {
            let id = graph.add_node(kind.clone(), at);
            if K::NAMED {
                let name = graph.unique_node_name(kind.label());
                if let Some(node) = graph.node_mut(id) {
                    node.name = name;
                }
            }
            added = Some(id);
            let Some(((other, socket), other_is_output)) = connect else {
                return;
            };
            let Some(other_ty) = graph.node(other).and_then(|n| {
                if other_is_output {
                    graph.output_def(n, socket)
                } else {
                    n.input_def(socket).copied()
                }
                .map(|d| d.ty)
            }) else {
                return;
            };
            if other_is_output {
                let mut inputs: Vec<&SocketDef> = kind
                    .inputs()
                    .iter()
                    .filter(|d| {
                        kind.input_visible(d.name)
                            && !kind.socketless(d.name)
                            && other_ty.connects_to(d.ty)
                    })
                    .collect();
                inputs.sort_by_key(|d| d.ty != other_ty);
                if let Some(def) = inputs.first() {
                    let _ = graph.connect(other, socket, id, def.name);
                }
            } else {
                let outputs = graph
                    .node(id)
                    .map(|n| graph.outputs_of(n))
                    .unwrap_or_default();
                let mut outputs: Vec<&SocketDef> = outputs
                    .iter()
                    .filter(|d| kind.output_visible(d.name) && d.ty.connects_to(other_ty))
                    .collect();
                outputs.sort_by_key(|d| d.ty != other_ty);
                if let Some(def) = outputs.first() {
                    let _ = graph.connect(id, def.name, other, socket);
                }
            }
        });
        let added = added.filter(|_| changed)?;
        self.material_editor.nodes.selected = vec![added];
        Some(added)
    }

    fn delete_selected_nodes<K: EditorKind>(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<u32> = self.material_editor.nodes.selected.clone();
        if ids.is_empty() {
            // X on a clicked wire cuts it.
            if let Some(link) = self.material_editor.nodes.selected_wire.clone() {
                self.cut_link::<K>(link, cx);
            }
            return;
        }
        let Some(graph) = K::graph(self) else {
            return;
        };
        let kept = ids
            .iter()
            .filter(|id| graph.node(**id).is_some_and(|n| n.kind.is_output()))
            .count();
        let ids: Vec<u32> = ids
            .into_iter()
            .filter(|id| graph.node(*id).is_some_and(|n| !n.kind.is_output()))
            .collect();
        if ids.is_empty() {
            self.status = "The output node stays: every graph needs one".into();
            return;
        }
        if !K::edit(self, true, cx, |graph| graph.remove_nodes(&ids)) {
            // The edit was refused and has said why.
            return;
        }
        self.material_editor.nodes.selected.clear();
        self.status = format!(
            "Deleted {}{}",
            count_nodes(ids.len()),
            if kept > 0 { " · the output stays" } else { "" }
        );
    }

    fn duplicate_selected_nodes<K: EditorKind>(&mut self, cx: &mut Context<Self>) {
        let ids = self.material_editor.nodes.selected.clone();
        if ids.is_empty() {
            self.status = "Select nodes to duplicate".into();
            return;
        }
        let Some(graph) = K::graph(self) else {
            return;
        };
        let (graph, copies) = match with_copies(graph, &ids) {
            Ok(result) => result,
            Err(message) => {
                self.status = message;
                return;
            }
        };
        // An edit that is refused says why itself.
        if K::edit(self, true, cx, |current| *current = graph) {
            self.status = format!("Duplicated {} · drag to place", count_nodes(copies.len()));
            self.material_editor.nodes.selected = copies;
        }
    }

    fn toggle_collapse<K: EditorKind>(&mut self, ids: Vec<u32>, cx: &mut Context<Self>) {
        let mut collapsed = false;
        let changed = K::edit(self, true, cx, |graph| {
            let collapse = ids
                .iter()
                .any(|id| graph.node(*id).is_some_and(|n| !n.collapsed));
            for id in &ids {
                if let Some(node) = graph.node_mut(*id) {
                    node.collapsed = collapse;
                }
            }
            collapsed = collapse;
        });
        if !changed {
            return;
        }
        self.status = format!(
            "{} {}",
            if collapsed { "Collapsed" } else { "Expanded" },
            count_nodes(ids.len())
        );
    }

    /// Remove one link.
    fn cut_link<K: EditorKind>(&mut self, link: Link, cx: &mut Context<Self>) {
        let cut = K::edit(self, true, cx, |graph| {
            graph.disconnect_link(&link);
        });
        if !cut {
            return;
        }
        let view = &mut self.material_editor.nodes;
        view.selected_wire = None;
        view.hover_wire = None;
        self.status = "Removed the link".into();
    }

    /// Bend `link` through a new reroute point at graph point `at`.
    fn add_reroute<K: EditorKind>(&mut self, link: Link, at: [f32; 2], cx: &mut Context<Self>) {
        let Some(graph) = K::graph(self) else {
            return;
        };
        let routes = wire_routes(&self.material_editor.nodes, graph);
        let Some(wire) = routes.iter().find(|wire| wire.link == link) else {
            return;
        };
        let Some((_, segment)) = wires::distance_to(&wire.route.points, at) else {
            return;
        };
        let mut points = graph.reroute_points(&link).to_vec();
        if points.len() >= sg::MAX_REROUTE_POINTS {
            self.status = format!(
                "A wire takes at most {} reroute points",
                sg::MAX_REROUTE_POINTS
            );
            return;
        }
        points.insert(
            wires::insertion_index(&wire.route, segment),
            at.map(arrange::snap),
        );
        let added = K::edit(self, true, cx, |graph| {
            graph.set_reroute_points(&link, points)
        });
        if !added {
            return;
        }
        self.material_editor.nodes.selected_wire = Some(link);
        self.status =
            "Added a reroute point · drag it to route the wire, double-click removes it".into();
    }

    fn remove_reroute<K: EditorKind>(&mut self, link: Link, index: usize, cx: &mut Context<Self>) {
        let Some(graph) = K::graph(self) else {
            return;
        };
        let mut points = graph.reroute_points(&link).to_vec();
        if index >= points.len() {
            return;
        }
        points.remove(index);
        let removed = K::edit(self, true, cx, |graph| {
            graph.set_reroute_points(&link, points)
        });
        if removed {
            self.status = "Removed the reroute point".into();
        }
    }

    fn toggle_preview<K: EditorKind>(&mut self, node: u32, cx: &mut Context<Self>) {
        K::edit(self, true, cx, |graph| {
            if let Some(node) = graph.node_mut(node) {
                node.preview = !node.preview;
            }
        });
    }

    /// Lay the graph out left to right (see [`arrange`]) and frame it.
    pub(crate) fn arrange_graph(&mut self, record: bool, cx: &mut Context<Self>) {
        per_domain!(self, arrange_nodes(record, cx));
    }

    fn arrange_nodes<K: EditorKind>(&mut self, record: bool, cx: &mut Context<Self>) {
        let Some(graph) = K::graph(self) else {
            return;
        };
        let view = &self.material_editor.nodes;
        let positions = arrange::arrange(
            graph,
            |node| node.kind.is_output(),
            |node| {
                let l = layout(view, graph, node);
                (l.width, l.height)
            },
            |node, input| {
                socket_at(view, graph, node, input, false).map(|p| p[1] - node.position[1])
            },
            |node, output| {
                socket_at(view, graph, node, output, true).map(|p| p[1] - node.position[1])
            },
        );
        K::edit(self, record, cx, |graph| {
            for (id, position) in positions {
                if let Some(node) = graph.node_mut(id) {
                    node.position = position;
                }
            }
            // Hand-placed bends belonged to the old layout.
            graph.reroutes.clear();
        });
        self.material_editor.nodes.needs_frame = true;
        self.status = "Arranged the graph left to right, in columns by depth".into();
        cx.notify();
    }

    /// Point the selected object's active material slot at `material`.
    fn assign_slot_material(&mut self, material: u64, cx: &mut Context<Self>) {
        self.material_editor.nodes.materials = None;
        let Some(object) = self.selected else {
            return;
        };
        if self.authoring_material() == Some(material) {
            cx.notify();
            return;
        }
        let slot = self.active_slot();
        self.end_live_tool(cx);
        self.history.checkpoint(&self.scene);
        match self.scene.assign_material(object, slot, material) {
            Ok(()) => {
                let name = self
                    .scene
                    .material(material)
                    .map(|data| data.name.clone())
                    .unwrap_or_default();
                self.status = format!("Material slot uses {name}");
                self.mark_edited();
            }
            Err(error) => self.status = format!("{error:#}"),
        }
        self.invalidate(true, cx);
    }

    /// A new material, or a copy of the current one, in the active slot.
    pub(crate) fn new_slot_material(&mut self, duplicate: bool, cx: &mut Context<Self>) {
        self.material_editor.nodes.materials = None;
        let Some(object) = self.selected else {
            return;
        };
        let source = self
            .authoring_material()
            .and_then(|id| self.scene.material(id))
            .filter(|_| duplicate)
            .map(|data| (data.name.clone(), data.material.clone()));
        let (name, material) = source.unwrap_or_else(|| {
            let mut material = Material {
                graph: Some(ShaderGraph::new_default()),
                ..Material::default()
            };
            let _ = material.sync_graph();
            ("Material".to_owned(), material)
        });
        if material.shader == supersolid_core::ShaderKind::Custom
            && !super::room_for_shader(&self.scene, None, Some(&material.custom_code))
        {
            self.status = super::no_room_for_shader();
            cx.notify();
            return;
        }
        let slot = self.active_slot();
        self.end_live_tool(cx);
        let before = self.scene.clone();
        let created = self
            .scene
            .create_material_data(name, material)
            .and_then(|id| self.scene.assign_material(object, slot, id).map(|_| id));
        match created {
            Ok(id) => {
                self.history.checkpoint_owned(before);
                let name = self
                    .scene
                    .material(id)
                    .map(|data| data.name.clone())
                    .unwrap_or_default();
                self.status = if duplicate {
                    format!("Duplicated the material as {name}")
                } else {
                    format!("New material {name}")
                };
                self.mark_edited();
            }
            Err(error) => {
                self.scene = before;
                self.status = format!("{error:#}");
            }
        }
        self.invalidate(true, cx);
    }

    /// Center the canvas on the graph point under `position` in the minimap.
    fn minimap_jump(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let view = &mut self.material_editor.nodes;
        let bounds = view.minimap_bounds.get();
        let [lo_x, lo_y, scale, ox, oy] = view.minimap_map.get();
        if scale <= 0. {
            return;
        }
        let local = [
            f32::from(position.x - bounds.left()),
            f32::from(position.y - bounds.top()),
        ];
        let g = [
            lo_x + (local[0] - ox) / scale,
            lo_y + (local[1] - oy) / scale,
        ];
        let size = view.bounds.get().size;
        view.pan = [
            f32::from(size.width) / 2. - g[0] * view.zoom,
            f32::from(size.height) / 2. - g[1] * view.zoom,
        ];
        cx.notify();
    }

    fn set_node_option<K: EditorKind>(
        &mut self,
        node: u32,
        option: usize,
        choice: usize,
        cx: &mut Context<Self>,
    ) {
        K::edit(self, true, cx, |graph| {
            choose_option(graph, node, option, choice)
        });
        self.material_editor.nodes.menu = None;
    }

    /// Point a node that reads an object (Object Info) at `object`.
    fn set_node_object<K: EditorKind>(
        &mut self,
        node: u32,
        object: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        K::edit(self, true, cx, |graph| {
            if let Some(n) = graph.node_mut(node) {
                n.kind.set_object(object);
            }
        });
        self.material_editor.nodes.menu = None;
    }

    fn toggle_input<K: EditorKind>(&mut self, node: u32, input: &str, cx: &mut Context<Self>) {
        K::edit(self, true, cx, |graph| {
            let on = graph
                .node(node)
                .and_then(|n| n.value(input))
                .is_some_and(|v| v.float() > 0.5);
            graph.set_value(node, input, Value::Float(if on { 0. } else { 1. }));
        });
    }

    /// Store `value` in graph `key`; `record` starts an undo step. Returns
    /// whether the stored value changed.
    fn set_value_of<K: EditorKind>(
        &mut self,
        key: GraphKey,
        target: ValueTarget,
        value: f32,
        record: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if !value.is_finite() {
            return false;
        }
        match target {
            ValueTarget::Input {
                node,
                input,
                component,
            } => K::edit_at(self, key, record, cx, |graph| {
                let integer = graph
                    .node(node)
                    .and_then(|n| n.input_def(input))
                    .is_some_and(|d| d.ty == SocketType::Integer);
                let value = match component {
                    None if integer => Value::Float(value.round()),
                    None => Value::Float(value),
                    Some(c) => {
                        let mut v = graph
                            .node(node)
                            .and_then(|n| n.value(input))
                            .map_or([0.; 3], |v| v.vec3());
                        v[c] = value;
                        Value::Vec3(v)
                    }
                };
                graph.set_value(node, input, value);
            }),
            ValueTarget::Material(name) => match key {
                GraphKey::Material(id) => self.edit_graph(id, record, cx, |_, material| {
                    sg::set_material_value(material, name, Value::Float(value))
                }),
                GraphKey::Modifier(..) => false,
            },
            ValueTarget::RampPosition { node, stop } => {
                K::edit_at(self, key, record, cx, |graph| {
                    if let Some((stops, _)) = graph.node_mut(node).and_then(|n| n.kind.ramp_mut())
                        && let Some(s) = stops.get_mut(stop)
                    {
                        s.position = value.clamp(0., 1.);
                    }
                })
            }
        }
    }

    /// Store the typed value in the graph it was typed for and close the
    /// field. Text that is not a number keeps the field open with a hint;
    /// returns false then.
    pub(crate) fn commit_node_typing(&mut self, cx: &mut Context<Self>) -> bool {
        match self.material_editor.nodes.typing.as_ref().map(|t| t.graph) {
            None => true,
            Some(GraphKey::Material(_)) => self.commit_typing_in::<NodeKind>(cx),
            Some(GraphKey::Modifier(..)) => self.commit_typing_in::<GeoNodeKind>(cx),
        }
    }

    fn commit_typing_in<K: EditorKind>(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(typing) = self.material_editor.nodes.typing.take() else {
            return true;
        };
        cx.notify();
        if typing.text == typing.initial {
            return true;
        }
        let Some(value) = typing.value() else {
            self.status = "Enter a number, e.g. 0.5, 1e-3 or (2+1)/4 · Esc cancel".into();
            self.material_editor.nodes.typing = Some(typing);
            return false;
        };
        let (key, target) = (typing.graph, typing.target);
        if self.set_value_of::<K>(key, target, value, true, cx)
            && let ValueTarget::RampPosition { node, .. } = target
        {
            self.finish_ramp_drag::<K>(key, node, cx);
        }
        true
    }

    /// Re-sort a ramp after its stop moved and keep the moved stop selected.
    fn finish_ramp_drag<K: EditorKind>(
        &mut self,
        key: GraphKey,
        node: u32,
        cx: &mut Context<Self>,
    ) {
        let selected = self.material_editor.nodes.ramp_stop.get(&node).copied();
        let mut new_index = None;
        K::edit_at(self, key, false, cx, |graph| {
            if let Some((stops, _)) = graph.node_mut(node).and_then(|n| n.kind.ramp_mut()) {
                let moved = selected.and_then(|i| stops.get(i).copied());
                sort_stops(stops);
                new_index = moved.and_then(|m| {
                    stops
                        .iter()
                        .position(|s| s.position == m.position && s.color == m.color)
                });
            }
        });
        if let Some(index) = new_index {
            self.material_editor.nodes.ramp_stop.insert(node, index);
        }
    }

    fn ramp_edit<K: EditorKind>(
        &mut self,
        node: u32,
        add: bool,
        at: Option<f32>,
        cx: &mut Context<Self>,
    ) {
        let selected = self
            .material_editor
            .nodes
            .ramp_stop
            .get(&node)
            .copied()
            .unwrap_or(0);
        let mut select = None;
        let changed = K::edit(self, true, cx, |graph| {
            let Some((stops, interpolation)) = graph.node_mut(node).and_then(|n| n.kind.ramp_mut())
            else {
                return;
            };
            if add {
                if stops.len() >= sg::MAX_RAMP_STOPS {
                    return;
                }
                let position = at.unwrap_or_else(|| {
                    let a = stops.get(selected).map_or(0., |s| s.position);
                    let b = stops.get(selected + 1).map_or(1., |s| s.position);
                    (a + b) / 2.
                });
                let color = ramp_color(stops, interpolation, position);
                stops.push(RampStop { position, color });
                sort_stops(stops);
                select = stops.iter().position(|s| s.position == position);
            } else if stops.len() > 2 && selected < stops.len() {
                stops.remove(selected);
                select = Some(selected.saturating_sub(1));
            }
        });
        if changed && let Some(index) = select {
            self.material_editor.nodes.ramp_stop.insert(node, index);
        }
    }

    pub(crate) fn node_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        per_domain!(self, node_press(event, window, cx));
    }

    fn node_press<K: EditorKind>(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        window.focus(&self.material_editor.nodes.focus, cx);
        if !self.commit_node_typing(cx) {
            return;
        }
        let had_popover = self.material_editor.nodes.search.is_some()
            || self.material_editor.nodes.menu.is_some()
            || self.material_editor.color.is_some();
        self.material_editor.nodes.search = None;
        self.material_editor.nodes.menu = None;
        self.material_editor.color = None;
        let Some(graph) = K::graph(self) else {
            return;
        };
        let view = &self.material_editor.nodes;
        let local = view.local(event.position);
        let hit = hit_test(view, graph, local);
        let shift = event.modifiers.shift;
        let double = event.click_count >= 2;
        let mut drag = None;
        let keep_wire = matches!(hit, Hit::Wire(_) | Hit::Reroute(..));
        match hit {
            Hit::Wire(index) => {
                if let Some(link) = graph.links.get(index).cloned() {
                    let at = view.to_graph(local);
                    if event.modifiers.alt {
                        self.cut_link::<K>(link, cx);
                    } else if double {
                        self.add_reroute::<K>(link, at, cx);
                    } else {
                        let view = &mut self.material_editor.nodes;
                        view.selected.clear();
                        view.selected_wire = Some(link);
                        self.status =
                            "Wire selected · X removes it, double-click adds a reroute point"
                                .into();
                    }
                }
            }
            Hit::Reroute(index, point) => {
                if let Some(link) = graph.links.get(index).cloned() {
                    if double || event.modifiers.alt {
                        self.remove_reroute::<K>(link, point, cx);
                    } else {
                        let view = &mut self.material_editor.nodes;
                        view.selected.clear();
                        view.selected_wire = Some(link.clone());
                        drag = Some(Drag::Reroute {
                            link,
                            index: point,
                            recorded: false,
                        });
                    }
                }
            }
            Hit::Output(node, output) => {
                drag = Some(Drag::Link {
                    anchor: (node, output),
                    from_output: true,
                    detached: None,
                    current: local,
                });
            }
            Hit::Input(node, input) => {
                drag = Some(match graph.link_into(node, input) {
                    Some(link) => {
                        let from = graph
                            .node(link.from)
                            .and_then(|n| graph.output_def(n, &link.output))
                            .map(|d| d.name)
                            .unwrap_or("");
                        Drag::Link {
                            anchor: (link.from, from),
                            from_output: true,
                            detached: Some((node, input)),
                            current: local,
                        }
                    }
                    None => Drag::Link {
                        anchor: (node, input),
                        from_output: false,
                        detached: None,
                        current: local,
                    },
                });
            }
            Hit::Collapse(node) => self.toggle_collapse::<K>(vec![node], cx),
            Hit::Preview(node) => self.toggle_preview::<K>(node, cx),
            Hit::Toggle(node, input) => self.toggle_input::<K>(node, input, cx),
            Hit::Group(node, group) => {
                // One lobe open at a time keeps the node short; Shift
                // keeps the others open.
                let groups = graph.node(node).map_or(&[][..], |n| n.kind.groups());
                let view = &mut self.material_editor.nodes;
                let opening = !view.group_open(node, group);
                let mut flip = vec![group];
                if opening && !shift {
                    flip.extend(
                        groups
                            .iter()
                            .copied()
                            .filter(|g| *g != group && view.group_open(node, g)),
                    );
                }
                for group in flip {
                    if !view.toggled_groups.remove(&(node, group)) {
                        view.toggled_groups.insert((node, group));
                    }
                }
            }
            Hit::Option(node, option)
                if graph
                    .node(node)
                    .is_some_and(|n| switch_option(&n.kind, option).is_some()) =>
            {
                // An Off/On setting is a check box, not a menu.
                let on = graph
                    .node(node)
                    .and_then(|n| switch_option(&n.kind, option))
                    .unwrap_or(false);
                self.set_node_option::<K>(node, option, usize::from(!on), cx);
            }
            Hit::Option(node, _) | Hit::Object(node) => {
                let option = match hit {
                    Hit::Option(_, option) => Some(option),
                    _ => None,
                };
                if !had_popover {
                    let row_y = graph.node(node).map_or(0., |n| {
                        let l = layout(view, graph, n);
                        let row = l.rows.iter().find(|r| match (r.kind, option) {
                            (RowKind::Option(i), Some(option)) => i == option,
                            (RowKind::Object, None) => true,
                            _ => false,
                        });
                        n.position[1] + row.map_or(HEADER, |r| r.y + r.h)
                    });
                    let x = graph.node(node).map_or(0., |n| n.position[0] + INSET);
                    let screen = view.to_local([x, row_y]);
                    self.material_editor.nodes.menu = Some(OptionMenu {
                        node,
                        option,
                        screen,
                    });
                }
            }
            Hit::Color(target) => {
                if !had_popover {
                    let anchor = event.position + point(px(-40.), px(14.));
                    self.open_color(target, anchor, cx);
                }
            }
            Hit::Value(target) => {
                if double {
                    self.start_typing::<K>(target);
                } else {
                    let start = value_of(self, graph, target).unwrap_or(0.);
                    drag = Some(Drag::Scrub {
                        target,
                        start_x: local[0],
                        start,
                        recorded: false,
                        moved: false,
                    });
                }
            }
            Hit::RampBar(node, t) => {
                if double {
                    self.ramp_edit::<K>(node, true, Some(t), cx);
                } else if let Some((stops, _)) = graph.node(node).and_then(|n| n.kind.ramp()) {
                    let nearest = stops
                        .iter()
                        .enumerate()
                        .min_by(|a, b| {
                            (a.1.position - t)
                                .abs()
                                .total_cmp(&(b.1.position - t).abs())
                        })
                        .map_or(0, |(i, _)| i);
                    self.material_editor.nodes.ramp_stop.insert(node, nearest);
                    drag = Some(Drag::RampStop {
                        node,
                        stop: nearest,
                        recorded: false,
                    });
                }
            }
            Hit::RampAdd(node) => self.ramp_edit::<K>(node, true, None, cx),
            Hit::RampRemove(node) => self.ramp_edit::<K>(node, false, None, cx),
            Hit::Header(node) | Hit::Body(node) => {
                let view = &mut self.material_editor.nodes;
                if shift {
                    if let Some(at) = view.selected.iter().position(|id| *id == node) {
                        view.selected.remove(at);
                    } else {
                        view.selected.push(node);
                    }
                } else if !view.selected.contains(&node) {
                    view.selected = vec![node];
                } else {
                    // Make it the active node (drawn last).
                    view.selected.retain(|id| *id != node);
                    view.selected.push(node);
                }
                if double && matches!(hit, Hit::Header(_)) {
                    self.toggle_collapse::<K>(vec![node], cx);
                } else if let Some(graph) = K::graph(self) {
                    let view = &self.material_editor.nodes;
                    let origins = view
                        .selected
                        .iter()
                        .filter_map(|id| graph.node(*id).map(|n| (*id, n.position)))
                        .collect();
                    drag = Some(Drag::Move {
                        start: view.to_graph(local),
                        origins,
                        recorded: false,
                    });
                }
            }
            Hit::Empty => {
                if !shift {
                    self.material_editor.nodes.selected.clear();
                }
                if double {
                    self.open_node_search(local, String::new(), None, cx);
                } else {
                    drag = Some(Drag::Box {
                        start: local,
                        current: local,
                        additive: shift,
                    });
                }
            }
        }
        if !keep_wire {
            self.material_editor.nodes.selected_wire = None;
        }
        self.material_editor.nodes.drag = drag;
        cx.notify();
    }

    fn start_typing<K: EditorKind>(&mut self, target: ValueTarget) {
        let graph = K::graph(self);
        let value = graph.and_then(|graph| value_of(self, graph, target));
        let degrees = matches!(target, ValueTarget::Input { node, input, .. }
            if graph
                .and_then(|graph| graph.node(node)?.input_def(input))
                .is_some_and(|def| unit_note(def.label).is_some()));
        self.material_editor.nodes.typing = self
            .node_target()
            .map(|graph| Typing::new(graph, target, value, degrees));
    }

    pub(crate) fn node_pan_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        window.focus(&self.material_editor.nodes.focus, cx);
        let view = &mut self.material_editor.nodes;
        view.drag = Some(Drag::Pan {
            last: view.local(event.position),
        });
        cx.notify();
    }

    pub(crate) fn node_context(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        window.focus(&self.material_editor.nodes.focus, cx);
        if self.node_target().is_none() {
            return;
        }
        let local = self.material_editor.nodes.local(event.position);
        self.open_node_search(local, String::new(), None, cx);
    }

    pub(crate) fn node_hover(
        &mut self,
        event: &MouseMoveEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = &self.material_editor.nodes;
        if view.drag.is_some() {
            return;
        }
        let local = view.local(event.position);
        let hit = match view.domain {
            Domain::Shader => NodeKind::graph(self).map(|graph| hit_test(view, graph, local)),
            Domain::Geometry => GeoNodeKind::graph(self).map(|graph| hit_test(view, graph, local)),
        }
        .unwrap_or(Hit::Empty);
        let hover_wire = match hit {
            Hit::Wire(index) | Hit::Reroute(index, _) => match view.domain {
                Domain::Shader => NodeKind::graph(self).and_then(|g| g.links.get(index).cloned()),
                Domain::Geometry => {
                    GeoNodeKind::graph(self).and_then(|g| g.links.get(index).cloned())
                }
            },
            _ => None,
        };
        let view = &mut self.material_editor.nodes;
        view.pointer = local;
        let hover = match hit {
            Hit::Output(..)
            | Hit::Input(..)
            | Hit::Value(_)
            | Hit::Preview(_)
            | Hit::Toggle(..)
            | Hit::Reroute(..)
            | Hit::Wire(_) => hit,
            _ => Hit::Empty,
        };
        if view.hover != hover || view.hover_wire != hover_wire {
            view.hover = hover;
            view.hover_wire = hover_wire;
            cx.notify();
        }
    }

    pub(crate) fn node_scroll(
        &mut self,
        event: &ScrollEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        let view = &self.material_editor.nodes;
        let local = view.local(event.position);
        let zoom_key = crate::command_modifier(event.modifiers) || event.modifiers.control;
        match event.delta {
            ScrollDelta::Lines(lines) => {
                let factor = 1.15_f32.powf(lines.y);
                self.zoom_nodes_at(local, view.zoom * factor, cx);
            }
            ScrollDelta::Pixels(delta) if zoom_key => {
                let factor = (f32::from(delta.y) * 0.01).exp();
                self.zoom_nodes_at(local, view.zoom * factor, cx);
            }
            ScrollDelta::Pixels(delta) => {
                let view = &mut self.material_editor.nodes;
                view.pan[0] += f32::from(delta.x);
                view.pan[1] += f32::from(delta.y);
                cx.notify();
            }
        }
    }

    pub(crate) fn node_pinch(
        &mut self,
        event: &PinchEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = &self.material_editor.nodes;
        let local = view.local(event.position);
        self.zoom_nodes_at(local, view.zoom * (1. + event.delta), cx);
    }

    pub(crate) fn node_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        per_domain!(self, node_key_in(event, window, cx));
    }

    fn node_key_in<K: EditorKind>(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A page without a graph has nothing for a key to do here.
        if K::graph(self).is_none() {
            return;
        }
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let command = crate::command_modifier(mods);
        let typed = event
            .keystroke
            .key_char
            .clone()
            .filter(|c| !command && !mods.control && c.chars().all(|c| !c.is_control()));
        // An open value field takes typing first.
        if let Some(typing) = self.material_editor.nodes.typing.as_mut() {
            match key {
                "enter" | "tab" => {
                    self.commit_node_typing(cx);
                }
                "escape" => self.material_editor.nodes.typing = None,
                _ => typing.key(event, cx),
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if let Some(search) = self.material_editor.nodes.search.as_mut() {
            let count = search_results::<K>(&search.query).len();
            match key {
                "escape" => self.material_editor.nodes.search = None,
                "enter" => {
                    let results = search_results::<K>(&search.query);
                    if let Some(kind) = results.get(search.index).cloned() {
                        let (at, connect) = (search.at, search.connect);
                        self.material_editor.nodes.search = None;
                        self.add_node(kind, at, connect, cx);
                    }
                }
                "up" => search.index = search.index.saturating_sub(1),
                "down" => search.index = (search.index + 1).min(count.saturating_sub(1)),
                "backspace" => {
                    search.query.pop();
                    search.index = 0;
                }
                _ => {
                    if let Some(text) = typed {
                        search.query.push_str(&text);
                        search.index = 0;
                    }
                }
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.material_editor.nodes.menu.is_some() && key == "escape" {
            self.material_editor.nodes.menu = None;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.material_editor.color.is_some() && key == "escape" {
            self.material_editor.color = None;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let pointer = self.material_editor.nodes.pointer;
        match key {
            "a" if mods.shift && !command => {
                self.open_node_search(pointer, String::new(), None, cx)
            }
            "a" if command => {
                let ids = K::graph(self)
                    .map(|g| g.nodes.iter().map(|n| n.id).collect())
                    .unwrap_or_default();
                self.material_editor.nodes.selected = ids;
            }
            "d" if command || mods.shift => self.duplicate_selected_nodes::<K>(cx),
            "x" | "delete" | "backspace" if !command => self.delete_selected_nodes::<K>(cx),
            "h" if !command && !mods.shift => {
                let ids = self.material_editor.nodes.selected.clone();
                if !ids.is_empty() {
                    self.toggle_collapse::<K>(ids, cx);
                }
            }
            "home" => self.frame_nodes::<K>(cx),
            "escape" => {
                let view = &mut self.material_editor.nodes;
                if view.selected.is_empty() && view.selected_wire.is_none() {
                    window.focus(&self.focus, cx);
                } else {
                    view.selected.clear();
                    view.selected_wire = None;
                }
            }
            _ => {
                // Typing a name opens search with it.
                if !command
                    && !mods.control
                    && let Some(text) = typed.filter(|t| t.chars().all(char::is_alphabetic))
                {
                    self.open_node_search(pointer, text, None, cx);
                } else if command || mods.control || key.starts_with('f') && key.len() > 1 {
                    // Workspace shortcuts (undo, save, the dock) still apply.
                    return;
                }
            }
        }
        cx.stop_propagation();
        cx.notify();
    }
}

fn drag_moved(s: &mut Studio, position: Point<Pixels>, mods: Modifiers, cx: &mut Context<Studio>) {
    match s.material_editor.nodes.domain {
        Domain::Shader => drag_moved_in::<NodeKind>(s, position, mods, cx),
        Domain::Geometry => drag_moved_in::<GeoNodeKind>(s, position, mods, cx),
    }
}

fn drag_moved_in<K: EditorKind>(
    s: &mut Studio,
    position: Point<Pixels>,
    mods: Modifiers,
    cx: &mut Context<Studio>,
) {
    let Some(key) = s.node_target() else {
        return;
    };
    let view = &mut s.material_editor.nodes;
    let local = view.local(position);
    view.pointer = local;
    let zoom = view.zoom;
    let graph_point = view.to_graph(local);
    let Some(drag) = view.drag.as_mut() else {
        return;
    };
    let changed = match drag {
        Drag::Pan { last } => {
            view.pan[0] += local[0] - last[0];
            view.pan[1] += local[1] - last[1];
            *last = local;
            cx.notify();
            false
        }
        Drag::Box { current, .. } | Drag::Link { current, .. } => {
            *current = local;
            cx.notify();
            false
        }
        Drag::Move {
            start,
            origins,
            recorded,
        } => {
            let offset = [graph_point[0] - start[0], graph_point[1] - start[1]];
            if !*recorded && offset[0].hypot(offset[1]) * zoom < 3. {
                return;
            }
            let record = !*recorded;
            // Nodes snap to the canvas grid; Ctrl moves them freely.
            let snap = !mods.control;
            let moves: Vec<(u32, [f32; 2])> = origins
                .iter()
                .map(|(id, origin)| {
                    let mut p = [origin[0] + offset[0], origin[1] + offset[1]];
                    if snap {
                        p = p.map(arrange::snap);
                    }
                    (*id, p)
                })
                .collect();
            K::edit(s, record, cx, |graph| {
                for (id, p) in &moves {
                    if let Some(node) = graph.node_mut(*id) {
                        node.position = *p;
                    }
                }
            })
        }
        Drag::Scrub {
            target,
            start_x,
            start,
            recorded,
            moved,
        } => {
            let dx = local[0] - *start_x;
            if !*moved && dx.abs() < 3. {
                return;
            }
            *moved = true;
            let target = *target;
            let start = *start;
            let record = !*recorded;
            let Some(graph) = K::graph(s) else {
                return;
            };
            let (min, max) = range_of(graph, target);
            let span = max - min;
            let mut per_pixel = if span.is_finite() && span > 0. && span <= 1000. {
                span / 240.
            } else {
                0.01
            };
            if mods.shift {
                per_pixel *= 0.1;
            }
            let mut value = start + dx * per_pixel;
            if span.is_finite() {
                value = value.clamp(min, max);
            }
            if mods.control {
                value = (value * 10.).round() / 10.;
            }
            s.set_value_of::<K>(key, target, value, record, cx)
        }
        Drag::RampStop {
            node,
            stop,
            recorded,
        } => {
            let (node, stop) = (*node, *stop);
            let record = !*recorded;
            let Some(graph) = K::graph(s) else {
                return;
            };
            let Some(n) = graph.node(node) else {
                return;
            };
            let width = n.kind.width();
            let x = graph_point[0] - n.position[0];
            let t = ((x - INSET) / (width - 2. * INSET)).clamp(0., 1.);
            s.set_value_of::<K>(key, ValueTarget::RampPosition { node, stop }, t, record, cx)
        }
        Drag::Reroute {
            link,
            index,
            recorded,
        } => {
            let record = !*recorded;
            let (link, index) = (link.clone(), *index);
            let at = if mods.control {
                graph_point
            } else {
                graph_point.map(arrange::snap)
            };
            K::edit(s, record, cx, |graph| {
                let mut points = graph.reroute_points(&link).to_vec();
                if let Some(point) = points.get_mut(index) {
                    *point = at;
                }
                graph.set_reroute_points(&link, points);
            })
        }
    };
    // Until something changes there is no undo step to continue: a value at
    // the end of its range, or a node snapped to where it was, stays put.
    if changed
        && let Some(recorded) = s
            .material_editor
            .nodes
            .drag
            .as_mut()
            .and_then(Drag::recorded)
    {
        *recorded = true;
    }
}

fn drag_released(
    s: &mut Studio,
    position: Point<Pixels>,
    mods: Modifiers,
    window: &mut Window,
    cx: &mut Context<Studio>,
) {
    match s.material_editor.nodes.domain {
        Domain::Shader => drag_released_in::<NodeKind>(s, position, mods, window, cx),
        Domain::Geometry => drag_released_in::<GeoNodeKind>(s, position, mods, window, cx),
    }
}

fn drag_released_in<K: EditorKind>(
    s: &mut Studio,
    position: Point<Pixels>,
    _: Modifiers,
    window: &mut Window,
    cx: &mut Context<Studio>,
) {
    let view = &mut s.material_editor.nodes;
    let local = view.local(position);
    let Some(drag) = view.drag.take() else {
        return;
    };
    match drag {
        Drag::Box {
            start,
            current,
            additive,
        } => {
            let Some(graph) = K::graph(s) else {
                return;
            };
            let view = &s.material_editor.nodes;
            let a = view.to_graph([start[0].min(current[0]), start[1].min(current[1])]);
            let b = view.to_graph([start[0].max(current[0]), start[1].max(current[1])]);
            let hits: Vec<u32> = graph
                .nodes
                .iter()
                .filter(|node| {
                    let l = layout(view, graph, node);
                    node.position[0] < b[0]
                        && node.position[0] + l.width > a[0]
                        && node.position[1] < b[1]
                        && node.position[1] + l.height > a[1]
                })
                .map(|node| node.id)
                .collect();
            let view = &mut s.material_editor.nodes;
            if !additive {
                view.selected.clear();
            }
            for id in hits {
                if !view.selected.contains(&id) {
                    view.selected.push(id);
                }
            }
        }
        Drag::Link {
            anchor,
            from_output,
            detached,
            ..
        } => {
            let Some(graph) = K::graph(s) else {
                return;
            };
            let hit = hit_test(&s.material_editor.nodes, graph, local);
            let link = match (from_output, hit) {
                (true, Hit::Input(node, input)) => Some((anchor.0, anchor.1, node, input)),
                (false, Hit::Output(node, output)) => Some((node, output, anchor.0, anchor.1)),
                _ => None,
            };
            if let Some((from, output, to, input)) = link {
                if detached == Some((to, input)) {
                    // Dropped back where it came from.
                } else {
                    let check = graph.can_connect(from, output, to, input);
                    // A re-routed link leaves only its own wire, even from
                    // a socket that takes several.
                    let moved =
                        detached.and_then(|(node, input)| graph.link_into(node, input).cloned());
                    match check {
                        Ok(()) => {
                            K::edit(s, true, cx, |graph| {
                                if let Some(link) = &moved {
                                    graph.disconnect_link(link);
                                }
                                let _ = graph.connect(from, output, to, input);
                            });
                        }
                        Err(error) => s.status = format!("{error:#}"),
                    }
                }
            } else if let Some((node, input)) = detached {
                let moved = graph.link_into(node, input).cloned();
                K::edit(s, true, cx, |graph| {
                    if let Some(link) = &moved {
                        graph.disconnect_link(link);
                    }
                });
            } else if hit == Hit::Empty {
                // Dropping a new link on empty canvas offers a node for it.
                s.open_node_search(local, String::new(), Some((anchor, from_output)), cx);
            }
        }
        Drag::Scrub { target, moved, .. } => {
            if !moved {
                s.start_typing::<K>(target);
            }
            if let ValueTarget::RampPosition { node, .. } = target
                && let Some(key) = s.node_target()
                && moved
            {
                s.finish_ramp_drag::<K>(key, node, cx);
            }
        }
        Drag::RampStop { node, recorded, .. } => {
            if let Some(key) = s.node_target()
                && recorded
            {
                s.finish_ramp_drag::<K>(key, node, cx);
            }
        }
        Drag::Pan { .. } | Drag::Move { .. } | Drag::Reroute { .. } => {}
    }
    window.focus(&s.material_editor.nodes.focus, cx);
    cx.notify();
}

/// Node kinds matching every word of `query`, best first.
pub(crate) fn search_results<K: EditorKind>(query: &str) -> Vec<K> {
    let query = query.trim().to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    let mut results: Vec<(usize, K)> = K::catalog()
        .into_iter()
        .filter(|kind| !kind.is_output())
        .filter_map(|kind| {
            let label = kind.label().to_lowercase();
            let haystack = format!(
                "{label} {} {}",
                kind.keywords(),
                kind.category().label().to_lowercase()
            );
            if !words.iter().all(|w| haystack.contains(w)) {
                return None;
            }
            let rank = if query.is_empty() {
                1
            } else if label.starts_with(&query) {
                0
            } else if label.contains(&query) {
                1
            } else {
                2
            };
            Some((rank, kind))
        })
        .collect();
    results.sort_by_key(|(rank, _)| *rank);
    results.into_iter().map(|(_, kind)| kind).collect()
}

// ---------------------------------------------------------------------------
// Drawing.

pub(crate) fn tab() -> DockTab {
    DockTab {
        id: "nodes",
        label: "Nodes",
        icon: Icon::Material,
        content,
        toolbar: Some(toolbar),
        shown: Some(shown),
    }
}

fn shown(s: &mut Studio, window: &mut Window, cx: &mut Context<Studio>) {
    if s.material_editor.nodes.framed_for != s.node_target() {
        s.material_editor.nodes.needs_frame = true;
    }
    window.focus(&s.material_editor.nodes.focus, cx);
}

/// Status bar keys while the canvas has focus: what acts on the selection
/// when there is one, how to start otherwise.
pub(crate) fn status_hints(s: &Studio) -> Vec<(&'static str, &'static str)> {
    let view = &s.material_editor.nodes;
    if !view.selected.is_empty() {
        vec![
            ("Drag", "Move on grid"),
            ("X", "Delete"),
            ("⇧ D", "Duplicate"),
            ("H", "Collapse"),
            ("Esc", "Deselect"),
        ]
    } else if view.selected_wire.is_some() {
        vec![
            ("X", "Remove link"),
            ("Double-click", "Add a bend point"),
            ("Esc", "Deselect"),
        ]
    } else {
        vec![
            ("⇧ A", "Add node"),
            ("Drag", "Connect or box select"),
            ("Double-click", "Bend a wire"),
            ("Alt", "Click a wire to cut it"),
            ("Home", "Frame all"),
        ]
    }
}

/// Shader or Geometry: which graph the tab edits, as one segmented choice
/// like the dock's own tabs.
fn domain_switch(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Div {
    let current = s.material_editor.nodes.domain;
    let mut track = segmented(t);
    for (domain, id, label, glyph, detail) in [
        (
            Domain::Shader,
            "nodes-domain-shader",
            "Shader",
            Icon::Material,
            "The selected object's material",
        ),
        (
            Domain::Geometry,
            "nodes-domain-geometry",
            "Geometry",
            Icon::Mesh,
            "The selected mesh's geometry nodes modifier",
        ),
    ] {
        let on = current == domain;
        track = track.child(
            segment(t, id, on, H_MD - 6.)
                .px(px(SP_2))
                .child(icon(
                    glyph,
                    ICON_SM,
                    if on { t.accent_text } else { t.text_muted },
                ))
                .child(label)
                .tooltip(tip_detail(t, label, detail, None))
                .on_click(cx.listener(move |s, _, window, cx| {
                    cx.stop_propagation();
                    s.set_node_domain(domain, window, cx);
                })),
        );
    }
    track
}

fn toolbar(t: Colors, s: &Studio, _: &Window, cx: &mut Context<Studio>) -> AnyElement {
    let bar = row().gap(px(SP_1_5)).child(domain_switch(t, s, cx));
    if s.material_editor.nodes.domain == Domain::Geometry {
        return geometry_toolbar(t, s, bar, cx).into_any_element();
    }
    let Some(material) = s.authoring() else {
        return bar.into_any_element();
    };
    let current = s.authoring_material();
    let data = current.and_then(|id| s.scene.material(id));
    let name = data.map(|data| data.name.clone()).unwrap_or_default();
    let users = current.map_or(0, |id| s.scene.material_users(id));
    let open = s.material_editor.nodes.materials.is_some();
    // The material slot: what this object wears, a menu of the scene's
    // materials, and new and duplicate beside it.
    let slot = row()
        .id("nodes-material-slot")
        .h(px(H_SM))
        .pl(px(SP_1_5))
        .pr(px(SP_1))
        .gap(px(SP_1_5))
        .rounded(px(R_SM))
        .bg(rgb(t.field))
        .border_1()
        .border_color(if open {
            rgb(t.focus).into()
        } else {
            field_edge(t)
        })
        .cursor_pointer()
        .hover(move |d| d.bg(rgb(t.field_hover)))
        .text_size(px(TEXT_MD))
        .child(
            div()
                .size(px(12.))
                .flex_shrink_0()
                .rounded_full()
                .border_1()
                .border_color(tint(0x000000, 0.35))
                .bg(rgb(swatch(material.base_color.to_array()))),
        )
        .child(
            div()
                .max_w(px(150.))
                .truncate()
                .text_color(rgb(t.text))
                .child(name),
        )
        .when(users > 1, |d| {
            d.child(
                div()
                    .text_size(px(TEXT_SM))
                    .text_color(rgb(t.text_faint))
                    .tabular()
                    .child(format!("{users} users")),
            )
        })
        .child(icon(Icon::ChevronDown, ICON_SM, t.text_faint))
        .tooltip(tip_detail(
            t,
            "Material",
            "The selected object's material · click to switch",
            None,
        ))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|s, event: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                let view = &mut s.material_editor.nodes;
                view.materials = if view.materials.is_some() {
                    None
                } else {
                    Some(event.position)
                };
                cx.notify();
            }),
        );
    let mut bar = bar
        .child(vrule(t, 16.))
        .child(slot)
        .child(
            icon_button(t, "nodes-material-new", Icon::NewPart, false, H_SM)
                .tooltip(tip_detail(
                    t,
                    "New material",
                    "A fresh OpenPBR graph in this slot",
                    None,
                ))
                .on_click(cx.listener(|s, _, _, cx| {
                    cx.stop_propagation();
                    s.new_slot_material(false, cx);
                })),
        )
        .child(
            icon_button(t, "nodes-material-duplicate", Icon::Duplicate, false, H_SM)
                .tooltip(tip_detail(
                    t,
                    "Duplicate material",
                    "Edit a copy without changing other objects",
                    None,
                ))
                .on_click(cx.listener(|s, _, _, cx| {
                    cx.stop_propagation();
                    s.new_slot_material(true, cx);
                })),
        );
    if let Some(graph) = material.graph.as_ref() {
        let issues = graph.issues();
        let editor = &s.material_editor;
        let shader_error = s
            .frame
            .as_ref()
            .and_then(|frame| frame.shader_error.as_ref())
            .is_some();
        let detached = material.shader != supersolid_core::ShaderKind::Custom;
        // Only this material's: the canvas may have moved on from another.
        let sync_error = editor
            .sync_error
            .as_ref()
            .filter(|(id, _)| Some(*id) == current)
            .map(|(_, error)| error);
        let (ink, text): (u32, SharedString) = if sync_error.is_some() {
            (t.danger, "Graph error".into())
        } else if editor.sync_pending.is_some() && editor.sync_pending == current {
            (t.warning, "Updating…".into())
        } else if detached {
            (t.text_faint, "Detached".into())
        } else if shader_error {
            (t.danger, "Compile error".into())
        } else if !issues.is_empty() {
            (
                t.warning,
                format!(
                    "{} {}",
                    issues.len(),
                    if issues.len() == 1 { "issue" } else { "issues" }
                )
                .into(),
            )
        } else if !graph.is_active() {
            (t.text_faint, "Not connected".into())
        } else {
            (t.success, "Up to date".into())
        };
        let detail: SharedString = sync_error
            .cloned()
            .or_else(|| issues.first().map(|i| i.message.clone()))
            .or_else(|| {
                detached.then(|| {
                    "The material uses its own OpenPBR values. Editing the graph drives it again."
                        .to_owned()
                })
            })
            .unwrap_or_else(|| {
                format!(
                    "{} nodes · {} links",
                    grouped(graph.nodes.len()),
                    grouped(graph.links.len())
                )
            })
            .into();
        bar = view_controls(t, s, bar.child(status_text(t, ink, text, detail)), cx);
    }
    bar.into_any_element()
}

/// 24992 as "24,992".
pub(crate) fn grouped(count: usize) -> String {
    crate::ui::format::count(count)
}

/// The graph's state as quiet text with a dot: status, not a control.
fn status_text(t: Colors, ink: u32, text: SharedString, detail: SharedString) -> Stateful<Div> {
    dock::status_text(t, ink, text)
        .id("nodes-status")
        .tooltip(tip(t, detail, None))
}

/// The geometry side's toolbar: the modifier being edited, its state, and
/// the view controls.
fn geometry_toolbar(t: Colors, s: &Studio, bar: Div, cx: &mut Context<Studio>) -> Div {
    let Some((object, index)) = s.geometry_target() else {
        return bar;
    };
    let Some(graph) = s.geometry_graph() else {
        return bar;
    };
    let name = s
        .scene
        .object_modifiers(object)
        .and_then(|stack| stack.get(index))
        .map(|m| m.name.clone())
        .unwrap_or_default();
    let owner = s
        .scene
        .object(object)
        .map(|o| o.name.clone())
        .unwrap_or_default();
    let label = row()
        .id("nodes-geometry-modifier")
        .h(px(H_SM))
        .px(px(SP_1_5))
        .gap(px(SP_1_5))
        .rounded(px(R_SM))
        .bg(rgb(t.field))
        .border_1()
        .border_color(field_edge(t))
        .text_size(px(TEXT_MD))
        .child(icon(Icon::Mesh, ICON_SM, t.text_muted))
        .child(
            div()
                .max_w(px(150.))
                .truncate()
                .text_color(rgb(t.text))
                .child(name),
        )
        .child(
            div()
                .max_w(px(110.))
                .truncate()
                .text_size(px(TEXT_SM))
                .text_color(rgb(t.text_faint))
                .child(owner),
        )
        .tooltip(tip_detail(
            t,
            "Geometry nodes modifier",
            "Its exposed inputs also show on the modifier's row in the Object panel",
            None,
        ));
    let issue = s.geometry_issue();
    let (vertices, faces) = s.scene.mesh_instance(object).map_or((0, 0), |instance| {
        (instance.mesh.positions.len(), instance.mesh.faces.len())
    });
    let (ink, text): (u32, SharedString) = if issue.is_some() {
        (t.danger, "Error".into())
    } else {
        (
            t.success,
            crate::ui::format::plural(faces, "face", "faces").into(),
        )
    };
    let detail: SharedString = issue
        .unwrap_or_else(|| {
            format!(
                "Up to date · {} vertices, {} faces · {} nodes, {} links",
                grouped(vertices),
                grouped(faces),
                grouped(graph.nodes.len()),
                grouped(graph.links.len())
            )
        })
        .into();
    view_controls(
        t,
        s,
        bar.child(vrule(t, 16.))
            .child(label)
            .child(status_text(t, ink, text, detail)),
        cx,
    )
}

/// Add node first, then the view controls as one group: zoom, fit,
/// arrange and the minimap. Shared by both sides.
fn view_controls(t: Colors, s: &Studio, bar: Div, cx: &mut Context<Studio>) -> Div {
    let minimap = s.material_editor.nodes.minimap;
    let zoom = row()
        .id("nodes-zoom")
        .h(px(H_SM))
        .min_w(px(46.))
        .px(px(SP_1_5))
        .justify_center()
        .rounded(px(R_SM))
        .cursor_pointer()
        .hover(|d| d.bg(rgb(t.control_hover)))
        .text_size(px(TEXT_MD))
        .text_color(rgb(t.text_muted))
        .tabular()
        .child(format!("{:.0}%", s.material_editor.nodes.zoom * 100.))
        .tooltip(tip_detail(
            t,
            "Zoom",
            "Click for 100% · pinch or ⌘ scroll zooms",
            None,
        ))
        .on_click(cx.listener(|s, _, _, cx| {
            cx.stop_propagation();
            let size = s.material_editor.nodes.bounds.get().size;
            let center = [f32::from(size.width) / 2., f32::from(size.height) / 2.];
            s.zoom_nodes_at(center, 1., cx);
        }));
    let view = row()
        .id("nodes-view")
        .flex_shrink_0()
        .p(px(2.))
        .gap(px(1.))
        .rounded(px(R_SM + 2.))
        .bg(rgb(t.sunken))
        .border_1()
        .border_color(rgb(if t.dark { t.hairline } else { t.border }))
        .child(zoom)
        .child(
            icon_button(t, "nodes-frame", Icon::FrameAll, false, H_SM)
                .tooltip(tip(t, "Frame all nodes", Some("Home")))
                .on_click(cx.listener(|s, _, _, cx| {
                    cx.stop_propagation();
                    s.frame_graph(cx);
                })),
        )
        .child(
            button(t, "nodes-arrange", "Arrange", None, Tone::Ghost)
                .tooltip(tip_detail(
                    t,
                    "Arrange",
                    "Lay the graph out left to right in columns by depth, on the grid",
                    None,
                ))
                .on_click(cx.listener(|s, _, _, cx| {
                    cx.stop_propagation();
                    s.arrange_graph(true, cx);
                })),
        )
        .child(
            icon_button(t, "nodes-minimap", Icon::Minimap, minimap, H_SM)
                .tooltip(tip_detail(
                    t,
                    if minimap {
                        "Hide the minimap"
                    } else {
                        "Show the minimap"
                    },
                    "It appears only while part of the graph is out of view",
                    None,
                ))
                .on_click(cx.listener(|s, _, _, cx| {
                    cx.stop_propagation();
                    let view = &mut s.material_editor.nodes;
                    view.minimap = !view.minimap;
                    cx.notify();
                })),
        );
    bar.child(vrule(t, 16.))
        .child(
            button(
                t,
                "nodes-add",
                "Add node",
                Some(Icon::Plus),
                Tone::Secondary,
            )
            .tooltip(tip(t, "Add a node", Some("Shift A")))
            .on_click(cx.listener(|s, _, window, cx| {
                cx.stop_propagation();
                let size = s.material_editor.nodes.bounds.get().size;
                let center = [f32::from(size.width) / 2. - 150., 40.];
                window.focus(&s.material_editor.nodes.focus, cx);
                s.open_node_search(center, String::new(), None, cx);
            })),
        )
        .child(view)
}

/// The scene's materials, with new and duplicate, for the slot menu.
fn material_menu(
    t: Colors,
    s: &Studio,
    at: Point<Pixels>,
    window: &Window,
    cx: &mut Context<Studio>,
) -> impl IntoElement {
    let current = s.authoring_material();
    let mut card = popover(t)
        .id("nodes-material-menu")
        .w(px(260.))
        .max_h(px(360.))
        .overflow_y_scroll()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    for (index, data) in s.scene.materials.iter().enumerate() {
        let id = data.id;
        let on = current == Some(id);
        let users = s.scene.material_users(id);
        card = card.child(
            row()
                .id(("nodes-material", index))
                .h(px(H_MD))
                .px(px(SP_2))
                .gap(px(SP_2))
                .rounded(px(R_SM))
                .cursor_pointer()
                .hover(|d| d.bg(rgb(t.control_hover)))
                .text_size(px(TEXT_MD))
                .child(
                    div()
                        .size(px(14.))
                        .flex_shrink_0()
                        .rounded_full()
                        .border_1()
                        .border_color(tint(0x000000, 0.35))
                        .bg(rgb(swatch(data.material.base_color.to_array()))),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .text_color(rgb(t.text))
                        .child(data.name.clone()),
                )
                .child(
                    div()
                        .text_size(px(TEXT_SM))
                        .text_color(rgb(t.text_faint))
                        .tabular()
                        .child(match users {
                            0 => "unused".to_owned(),
                            1 => "1 user".to_owned(),
                            n => format!("{n} users"),
                        }),
                )
                .child(
                    div()
                        .w(px(ICON_SM))
                        .when(on, |d| d.child(icon(Icon::Check, ICON_SM, t.accent_text))),
                )
                .on_click(cx.listener(move |s, _, _, cx| {
                    cx.stop_propagation();
                    s.assign_slot_material(id, cx);
                })),
        );
    }
    let action = |id: &'static str,
                  glyph: Icon,
                  label: &'static str,
                  duplicate: bool,
                  cx: &mut Context<Studio>| {
        row()
            .id(id)
            .h(px(H_MD))
            .px(px(SP_2))
            .gap(px(SP_2))
            .rounded(px(R_SM))
            .cursor_pointer()
            .hover(|d| d.bg(rgb(t.control_hover)))
            .text_size(px(TEXT_MD))
            .text_color(rgb(t.text))
            .child(icon(glyph, ICON_SM, t.text_muted))
            .child(label)
            .on_click(cx.listener(move |s, _, _, cx| {
                cx.stop_propagation();
                s.new_slot_material(duplicate, cx);
            }))
    };
    card = card
        .child(div().my(px(SP_1)).h(px(1.)).bg(rgb(t.hairline)))
        .child(action(
            "nodes-material-menu-new",
            Icon::NewPart,
            "New material",
            false,
            cx,
        ))
        .child(action(
            "nodes-material-menu-duplicate",
            Icon::Duplicate,
            "Duplicate material",
            true,
            cx,
        ));
    let size = window.viewport_size();
    deferred(
        anchored().position(point(px(0.), px(0.))).child(
            div()
                .w(size.width)
                .h(size.height)
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|s, _, _, cx| {
                        cx.stop_propagation();
                        s.material_editor.nodes.materials = None;
                        cx.notify();
                    }),
                )
                .child(
                    anchored()
                        .position(at + point(px(0.), px(14.)))
                        .snap_to_window_with_margin(px(SP_2))
                        .child(card),
                ),
        ),
    )
    .with_priority(2)
}

/// What the tab shows. The whole page takes the keyboard, not only a graph:
/// undo can take the graph away and redo bring it back.
fn content(t: Colors, s: &Studio, window: &Window, cx: &mut Context<Studio>) -> AnyElement {
    let page = match s.material_editor.nodes.domain {
        Domain::Shader => shader_content(t, s, window, cx),
        Domain::Geometry => geometry_content(t, s, window, cx),
    };
    div()
        .size_full()
        .track_focus(&s.material_editor.nodes.focus)
        .on_key_down(cx.listener(Studio::node_key))
        .child(page)
        .into_any_element()
}

/// The Shader side of the tab: the material's graph, or a way to make one.
fn shader_content(t: Colors, s: &Studio, window: &Window, cx: &mut Context<Studio>) -> AnyElement {
    let Some(material) = s.authoring() else {
        return dock::empty(
            t,
            Icon::Material,
            "No material selected",
            "Select an object to edit its material as a node graph.",
        )
        .into_any_element();
    };
    let Some(graph) = material.graph.as_ref() else {
        let custom = material.shader == supersolid_core::ShaderKind::Custom;
        return dock::empty(
            t,
            Icon::Material,
            "This material has no node graph",
            if custom {
                "Converting builds a graph from the material's values and image textures and replaces its custom code."
            } else {
                "Converting builds a graph from the material's values and image textures. The material looks the same until you add nodes."
            },
        )
        .child(
            row().gap(px(SP_2)).pt(px(SP_1)).child(
                button(
                    t,
                    "convert-to-nodes",
                    "Convert material to nodes",
                    Some(Icon::Material),
                    Tone::Primary,
                )
                .on_click(cx.listener(|s, _, _, cx| {
                    cx.stop_propagation();
                    s.convert_material_to_nodes(cx);
                })),
            ),
        )
        .into_any_element();
    };
    canvas_view(t, s, graph, window, cx).into_any_element()
}

/// The Geometry side of the tab: the selected mesh's geometry nodes graph,
/// or a way to add one.
fn geometry_content(
    t: Colors,
    s: &Studio,
    window: &Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    if let Some(graph) = s.geometry_graph() {
        return canvas_view(t, s, graph, window, cx).into_any_element();
    }
    if s.modifier_target().is_none() {
        return dock::empty(
            t,
            Icon::Mesh,
            "No mesh selected",
            "Select a mesh object to build or change it with geometry nodes.",
        )
        .into_any_element();
    }
    let action = |id: &'static str, label: &'static str, preset: GeometryPreset, tone| {
        button(t, id, label, Some(Icon::Plus), tone).on_click(cx.listener(
            move |s, _, window, cx| {
                cx.stop_propagation();
                s.add_geometry_nodes(preset, window, cx);
            },
        ))
    };
    dock::empty(
        t,
        Icon::Mesh,
        "No geometry nodes on this object",
        "A Geometry Nodes modifier builds or changes the mesh with a node graph. Start from an empty graph or a scatter setup.",
    )
    .child(
        row()
            .gap(px(SP_2))
            .pt(px(SP_1))
            .child(action(
                "geometry-nodes-new",
                "Geometry nodes",
                GeometryPreset::Passthrough,
                Tone::Primary,
            ))
            .child(action(
                "geometry-nodes-scatter",
                "Scatter on surface",
                GeometryPreset::ScatterOnSurface,
                Tone::Secondary,
            )),
    )
    .into_any_element()
}

/// How a wire stands out: dimmed beside a selection, plain, attached to a
/// selected node, or under the pointer or clicked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Emphasis {
    Dim,
    Normal,
    Strong,
    Hot,
}

/// A wire to draw, in canvas-local pixels.
struct Wire {
    points: Vec<[f32; 2]>,
    reroutes: Vec<[f32; 2]>,
    color: u32,
    emphasis: Emphasis,
}

/// Whether every node is inside the canvas's view.
fn graph_fits<K: EditorKind>(view: &NodeView, graph: &NodeGraph<K>) -> bool {
    let size = view.bounds.get().size;
    let (w, h) = (f32::from(size.width), f32::from(size.height));
    graph.nodes.iter().all(|node| {
        let l = layout(view, graph, node);
        let a = view.to_local(node.position);
        let b = view.to_local([node.position[0] + l.width, node.position[1] + l.height]);
        a[0] >= 0. && a[1] >= 0. && b[0] <= w && b[1] <= h
    })
}

/// The whole graph in a corner, with the canvas's view as a frame; click or
/// drag in it to move the view.
fn minimap<K: EditorKind>(
    t: Colors,
    view: &NodeView,
    graph: &NodeGraph<K>,
    cx: &mut Context<Studio>,
) -> impl IntoElement {
    let rects: Vec<([f32; 4], u32, bool)> = graph
        .nodes
        .iter()
        .map(|node| {
            let l = layout(view, graph, node);
            (
                [node.position[0], node.position[1], l.width, l.height],
                category_color(node.kind.category()),
                view.selected.contains(&node.id),
            )
        })
        .collect();
    let canvas_size = view.bounds.get().size;
    let a = view.to_graph([0., 0.]);
    let b = view.to_graph([f32::from(canvas_size.width), f32::from(canvas_size.height)]);
    let visible = [a[0], a[1], b[0] - a[0], b[1] - a[1]];
    let mut lo = [visible[0], visible[1]];
    let mut hi = [visible[0] + visible[2], visible[1] + visible[3]];
    for (r, _, _) in &rects {
        lo = [lo[0].min(r[0]), lo[1].min(r[1])];
        hi = [hi[0].max(r[0] + r[2]), hi[1].max(r[1] + r[3])];
    }
    let margin = 8.;
    let (bw, bh) = ((hi[0] - lo[0]).max(1.), (hi[1] - lo[1]).max(1.));
    let scale = ((MINIMAP_W - 2. * margin) / bw).min((MINIMAP_H - 2. * margin) / bh);
    let offset = [(MINIMAP_W - bw * scale) / 2., (MINIMAP_H - bh * scale) / 2.];
    view.minimap_map
        .set([lo[0], lo[1], scale, offset[0], offset[1]]);
    let bounds_cell = view.minimap_bounds.clone();
    let frame = t.accent;
    let ring = tint(t.accent, 0.9);
    // A light card, no shadow, faded until the pointer reaches it: the
    // graph shows through faintly without its text competing.
    div()
        .id("nodes-minimap")
        .absolute()
        .right(px(SP_2))
        .bottom(px(SP_2))
        .w(px(MINIMAP_W))
        .h(px(MINIMAP_H))
        .rounded(px(R_MD))
        .overflow_hidden()
        .bg(tint(t.surface, 0.8))
        .border_1()
        .border_color(tint(t.text, 0.06))
        .opacity(0.85)
        .hover(|d| d.opacity(1.))
        .cursor(CursorStyle::PointingHand)
        .child(
            canvas(
                move |bounds, _, _| bounds_cell.set(bounds),
                move |bounds, _, window, _| {
                    let o = bounds.origin;
                    let at = |x: f32, y: f32| {
                        point(
                            o.x + px(offset[0] + (x - lo[0]) * scale),
                            o.y + px(offset[1] + (y - lo[1]) * scale),
                        )
                    };
                    for (r, color, selected) in &rects {
                        let w = (r[2] * scale).max(2.);
                        let h = (r[3] * scale).max(2.);
                        let mut quad = fill(
                            Bounds::new(at(r[0], r[1]), size(px(w), px(h))),
                            tint(*color, 0.32),
                        )
                        .corner_radii(px(2.));
                        if *selected {
                            quad = quad.border_widths(px(1.)).border_color(ring);
                        }
                        window.paint_quad(quad);
                    }
                    window.paint_quad(
                        fill(
                            Bounds::new(
                                at(visible[0], visible[1]),
                                size(px(visible[2] * scale), px(visible[3] * scale)),
                            ),
                            tint(frame, 0.05),
                        )
                        .border_widths(px(1.))
                        .border_color(tint(frame, 0.6))
                        .corner_radii(px(2.)),
                    );
                },
            )
            .size_full(),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|s, event: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                s.minimap_jump(event.position, cx);
            }),
        )
        .on_mouse_move(cx.listener(|s, event: &MouseMoveEvent, _, cx| {
            if event.pressed_button == Some(MouseButton::Left) {
                cx.stop_propagation();
                s.minimap_jump(event.position, cx);
            }
        }))
}

fn canvas_view<K: EditorKind>(
    t: Colors,
    s: &Studio,
    graph: &NodeGraph<K>,
    window: &Window,
    cx: &mut Context<Studio>,
) -> impl IntoElement {
    let view = &s.material_editor.nodes;
    let zoom = view.zoom;
    // Wires, in canvas-local pixels.
    let detached = match &view.drag {
        Some(Drag::Link { detached, .. }) => *detached,
        _ => None,
    };
    let focus = !view.selected.is_empty() || view.selected_wire.is_some();
    let mut wires = Vec::new();
    for wire in wire_routes(view, graph).iter() {
        let link = &wire.link;
        if detached.is_some_and(|(n, i)| n == link.to && i == link.input) {
            continue;
        }
        let emphasis = if view.hover_wire.as_ref() == Some(link)
            || view.selected_wire.as_ref() == Some(link)
        {
            Emphasis::Hot
        } else if view.selected.contains(&link.from) || view.selected.contains(&link.to) {
            Emphasis::Strong
        } else if focus {
            Emphasis::Dim
        } else {
            Emphasis::Normal
        };
        wires.push(Wire {
            points: wire
                .route
                .points
                .iter()
                .map(|p| view.to_local(*p))
                .collect(),
            reroutes: wire
                .route
                .via
                .iter()
                .map(|at| view.to_local(wire.route.points[*at]))
                .collect(),
            color: socket_color(wire.ty),
            emphasis,
        });
    }
    // Highlighted wires draw over the rest.
    wires.sort_by_key(|wire| wire.emphasis);
    let pending = match &view.drag {
        Some(Drag::Link {
            anchor,
            from_output,
            current,
            ..
        }) => graph.node(anchor.0).and_then(|node| {
            let def = if *from_output {
                graph.output_def(node, anchor.1)
            } else {
                node.input_def(anchor.1).copied()
            }?;
            let p = socket_at(view, graph, node, anchor.1, *from_output)?;
            let cursor = view.to_graph(*current);
            let (from, to) = if *from_output {
                (p, cursor)
            } else {
                (cursor, p)
            };
            Some(Wire {
                points: wires::curve(from, to)
                    .into_iter()
                    .map(|p| view.to_local(p))
                    .collect(),
                reroutes: Vec::new(),
                color: socket_color(def.ty),
                emphasis: Emphasis::Hot,
            })
        }),
        _ => None,
    };
    let marquee = match &view.drag {
        Some(Drag::Box { start, current, .. }) => Some((*start, *current)),
        _ => None,
    };
    let pan = view.pan;
    let bounds_cell = view.bounds.clone();
    let grid_minor = tint(t.text, 0.07);
    let grid_major = tint(t.text, 0.13);
    let accent = t.accent;
    let canvas_bg = t.sunken;
    let backdrop = canvas(
        move |bounds, _, _| {
            bounds_cell.set(bounds);
        },
        move |bounds, _, window, _| {
            let origin = bounds.origin;
            let at = |p: [f32; 2]| point(origin.x + px(p[0]), origin.y + px(p[1]));
            // Dot grid: 20 units with a stronger dot every 100.
            let step = 20. * zoom;
            if step >= 6. {
                let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                let first_x = (-pan[0] / step).floor() as i64;
                let first_y = (-pan[1] / step).floor() as i64;
                let columns = (w / step).ceil() as i64 + 1;
                let rows = (h / step).ceil() as i64 + 1;
                for i in first_x..first_x + columns {
                    for j in first_y..first_y + rows {
                        let major = i % 5 == 0 && j % 5 == 0;
                        if !major && step < 10. {
                            continue;
                        }
                        let x = pan[0] + i as f32 * step;
                        let y = pan[1] + j as f32 * step;
                        let r = if major { 1.5 } else { 1. };
                        window.paint_quad(
                            fill(
                                Bounds::new(at([x - r, y - r]), size(px(2. * r), px(2. * r))),
                                if major { grid_major } else { grid_minor },
                            )
                            .corner_radii(px(r)),
                        );
                    }
                }
            }
            let width = (2. * zoom).clamp(1.25, 3.);
            let stroke = |window: &mut Window, points: &[[f32; 2]], width: f32, color: Hsla| {
                let Some((first, rest)) = points.split_first() else {
                    return;
                };
                let mut path = PathBuilder::stroke(px(width));
                path.move_to(at(*first));
                for p in rest {
                    path.line_to(at(*p));
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, color);
                }
            };
            for wire in wires.iter().chain(pending.iter()) {
                let (w, alpha) = match wire.emphasis {
                    Emphasis::Dim => (width, 0.4),
                    Emphasis::Normal => (width, 0.75),
                    Emphasis::Strong => (width + 0.75, 1.),
                    Emphasis::Hot => (width + 1.25, 1.),
                };
                if wire.emphasis == Emphasis::Hot {
                    // A dark casing lifts the hot wire off the ones it crosses.
                    stroke(window, &wire.points, w + 3., tint(canvas_bg, 0.9));
                }
                stroke(window, &wire.points, w, tint(wire.color, alpha));
                let r = (4.5 * zoom).clamp(3., 6.);
                for p in &wire.reroutes {
                    window.paint_quad(
                        fill(
                            Bounds::new(at([p[0] - r, p[1] - r]), size(px(2. * r), px(2. * r))),
                            tint(wire.color, alpha.max(0.85)),
                        )
                        .corner_radii(px(r))
                        .border_widths(px(1.5))
                        .border_color(tint(canvas_bg, 0.95)),
                    );
                }
            }
            if let Some((a, b)) = marquee {
                let lo = [a[0].min(b[0]), a[1].min(b[1])];
                let hi = [a[0].max(b[0]), a[1].max(b[1])];
                window.paint_quad(
                    fill(
                        Bounds::new(at(lo), size(px(hi[0] - lo[0]), px(hi[1] - lo[1]))),
                        tint(accent, 0.08),
                    )
                    .border_widths(px(1.))
                    .border_color(tint(accent, 0.7)),
                );
            }
        },
    )
    .absolute()
    .size_full();

    // Nodes inside the box being dragged show as selected before release.
    let boxed: HashSet<u32> = match &view.drag {
        Some(Drag::Box { start, current, .. }) => {
            let a = view.to_graph([start[0].min(current[0]), start[1].min(current[1])]);
            let b = view.to_graph([start[0].max(current[0]), start[1].max(current[1])]);
            graph
                .nodes
                .iter()
                .filter(|node| {
                    let l = layout(view, graph, node);
                    node.position[0] < b[0]
                        && node.position[0] + l.width > a[0]
                        && node.position[1] < b[1]
                        && node.position[1] + l.height > a[1]
                })
                .map(|node| node.id)
                .collect()
        }
        _ => HashSet::new(),
    };
    let issues = K::issues(s, graph);
    let mut surface = div()
        .id("node-canvas")
        .relative()
        .size_full()
        .overflow_hidden()
        .bg(rgb(t.sunken))
        .font_family(FONT_UI)
        .cursor(match view.hover {
            Hit::Output(..) | Hit::Input(..) => CursorStyle::Crosshair,
            Hit::Value(_) => CursorStyle::ResizeLeftRight,
            Hit::Reroute(..) => CursorStyle::OpenHand,
            Hit::Wire(_) | Hit::Toggle(..) => CursorStyle::PointingHand,
            _ => CursorStyle::Arrow,
        })
        .on_mouse_down(MouseButton::Left, cx.listener(Studio::node_mouse_down))
        .on_mouse_down(MouseButton::Middle, cx.listener(Studio::node_pan_down))
        .on_mouse_down(MouseButton::Right, cx.listener(Studio::node_context))
        .on_mouse_move(cx.listener(Studio::node_hover))
        .on_scroll(cx.listener(Studio::node_scroll))
        .on_pinch(cx.listener(Studio::node_pinch))
        .child(backdrop);
    for node in draw_order(view, graph) {
        let warn = issues.iter().any(|issue| issue.node == Some(node.id));
        let boxed = boxed.contains(&node.id);
        surface = surface.child(node_element(t, s, graph, node, warn, boxed));
    }
    if graph.nodes.len() <= 2 {
        surface = surface.child(
            div()
                .absolute()
                .left(px(SP_3))
                .bottom(px(SP_3))
                .text_size(px(TEXT_SM))
                .text_color(rgb(t.text_faint))
                .child("Shift A or right click adds a node · Drag from a socket to connect"),
        );
    }
    // The minimap shows only while part of the graph is out of view.
    if view.minimap && !graph_fits(view, graph) {
        surface = surface.child(minimap(t, view, graph, cx));
    }
    surface = surface
        .children(search_popover::<K>(t, s, cx))
        .children(option_menu(t, s, graph, cx))
        .children(color_popover(t, s, window, cx));
    if let Some(at) = view.materials {
        surface = surface.child(material_menu(t, s, at, window, cx));
    }
    if view.drag.is_some() {
        surface = surface.child(pointer_capture(cx, drag_moved, drag_released));
    }
    surface
}

fn node_element<K: EditorKind>(
    t: Colors,
    s: &Studio,
    graph: &NodeGraph<K>,
    node: &GraphNode<K>,
    warn: bool,
    boxed: bool,
) -> impl IntoElement {
    let view = &s.material_editor.nodes;
    let z = view.zoom;
    let layout = layout(view, graph, node);
    let at = view.to_local(node.position);
    let selected = view.selected.contains(&node.id) || boxed;
    let active = view.selected.last() == Some(&node.id);
    let category = category_color(node.kind.category());
    // The header carries the category; selection deepens it.
    let header = blend(
        t.raised,
        category,
        match (active, selected) {
            (true, _) => 0.34,
            (false, true) => 0.26,
            _ => 0.15,
        },
    );
    let text = |size: f32| px((size * z).max(4.));
    let mut element = div()
        .absolute()
        .left(px(at[0]))
        .top(px(at[1]))
        .w(px(layout.width * z))
        .h(px(layout.height * z))
        .rounded(px(R_MD * z))
        .bg(rgb(t.overlay))
        .border_1()
        .border_color(rgb(if active {
            t.accent
        } else if selected {
            t.accent_border
        } else {
            t.border
        }))
        .shadow(elevation(t, if selected { 2 } else { 1 }))
        .text_size(text(TEXT_LG))
        .text_color(rgb(t.text));
    // Header with the category stripe.
    element = element.child(
        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(HEADER * z))
            .rounded_t(px(R_MD * z))
            .when(!node.collapsed, |d| {
                d.border_b_1().border_color(rgb(t.hairline))
            })
            .when(node.collapsed, |d| d.rounded_b(px(R_MD * z)))
            .bg(rgb(header))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px((2. * z).max(1.)))
                    .rounded_t(px(R_MD * z))
                    .bg(rgb(category)),
            )
            .child(
                row()
                    .absolute()
                    .top(px(3. * z))
                    .bottom_0()
                    .left(px(6. * z))
                    .right(px(8. * z))
                    .gap(px(4. * z))
                    .child(icon(
                        if node.collapsed {
                            Icon::ChevronRight
                        } else {
                            Icon::ChevronDown
                        },
                        (12. * z).max(4.),
                        t.text_faint,
                    ))
                    .child(
                        row()
                            .flex_1()
                            .min_w(px(0.))
                            .gap(px(5. * z))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(text(14.))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_weight(WEIGHT_SEMIBOLD)
                                    .text_color(rgb(t.text))
                                    .child(if node.name.is_empty() {
                                        SharedString::from(node.kind.label())
                                    } else {
                                        SharedString::from(node.name.clone())
                                    }),
                            )
                            // A renamed node still says what it is, unless
                            // its name already starts the same way.
                            .when(renamed(&node.name, node.kind.label()), |d| {
                                d.child(
                                    div()
                                        .min_w(px(0.))
                                        .overflow_hidden()
                                        .text_size(text(TEXT_SM))
                                        .text_color(rgb(t.text_faint))
                                        .child(node.kind.label()),
                                )
                            }),
                    )
                    .when(warn, |d| {
                        d.child(icon(Icon::Warning, (12. * z).max(4.), t.warning))
                    })
                    // The preview folds away from its own switch.
                    .when(node.kind.previews() && !node.collapsed, |d| {
                        let hot = view.hover == Hit::Preview(node.id);
                        d.child(icon(
                            if node.preview {
                                Icon::Image
                            } else {
                                Icon::EyeOff
                            },
                            (13. * z).max(4.),
                            if hot {
                                t.text
                            } else if node.preview {
                                t.text_muted
                            } else {
                                t.text_faint
                            },
                        ))
                    }),
            ),
    );
    if !node.collapsed {
        for row in &layout.rows {
            element = element.child(row_element(t, s, graph, node, *row, layout.width));
        }
    }
    // Sockets.
    let radius = (5. * z).max(2.5);
    // Sockets that take several links are drawn as tall pills.
    let socket = |p: [f32; 2], ty: SocketType, hot: bool, multi: bool| {
        let r = if hot { radius * 1.35 } else { radius };
        let h = if multi { r * 3.2 } else { 2. * r };
        div()
            .absolute()
            .left(px((p[0] - node.position[0]) * z - r))
            .top(px((p[1] - node.position[1]) * z - h / 2.))
            .w(px(2. * r))
            .h(px(h))
            .rounded_full()
            .bg(rgb(socket_color(ty)))
            .border(px((1.5 * z).max(1.)))
            .border_color(rgb(if hot { t.text } else { t.overlay }))
    };
    let mut drawn_groups: Vec<&str> = Vec::new();
    for def in node.kind.inputs() {
        if !node.kind.input_visible(def.name) || node.kind.socketless(def.name) {
            continue;
        }
        let linked = graph.link_into(node.id, def.name).is_some();
        if node.collapsed && !linked {
            continue;
        }
        if let Some(group) = def.group
            && !view.group_open(node.id, group)
        {
            if !linked || drawn_groups.contains(&group) {
                continue;
            }
            drawn_groups.push(group);
        }
        if let Some(p) = socket_at(view, graph, node, def.name, false) {
            let hot = view.hover == Hit::Input(node.id, def.name);
            let multi = node.kind.multi_input(def.name);
            element = element.child(socket(p, def.ty, hot, multi));
        }
    }
    for def in graph.outputs_of(node).iter() {
        if !node.kind.output_visible(def.name) {
            continue;
        }
        if let Some(p) = socket_at(view, graph, node, def.name, true) {
            let hot = view.hover == Hit::Output(node.id, def.name);
            element = element.child(socket(p, def.ty, hot, false));
        }
    }
    // Selection ring just outside the node's edge: 2 px of accent on the
    // active node, a lighter 1 px on the rest of the selection.
    if selected {
        let w = if active { 2. } else { 1. };
        element = element.child(
            div()
                .absolute()
                .left(px(-w - 1.))
                .top(px(-w - 1.))
                .right(px(-w - 1.))
                .bottom(px(-w - 1.))
                .rounded(px(R_MD * z + w))
                .border(px(w))
                .border_color(if active {
                    hex(t.accent)
                } else {
                    tint(t.accent, 0.5)
                }),
        );
    }
    element
}

/// The input that turns lobe `group` of an OpenPBR node on and off.
fn lobe_weight<K: GraphKind>(kind: &K, group: &str) -> Option<&'static str> {
    if matches!(group, "Base" | "Specular" | "Geometry") {
        return None;
    }
    kind.inputs()
        .iter()
        .find(|d| {
            d.group == Some(group)
                && matches!(d.fallback, Fallback::Material)
                && (d.name.ends_with("_weight") || d.name == "emission_luminance")
        })
        .map(|d| d.name)
}

/// "1 node", "3 nodes".
fn count_nodes(count: usize) -> String {
    if count == 1 {
        "1 node".into()
    } else {
        format!("{count} nodes")
    }
}

/// An Off/On setting, drawn as a check box: whether it is on.
fn switch_option<K: GraphKind>(kind: &K, option: usize) -> Option<bool> {
    let options = kind.options();
    let (_, choices, current) = options.get(option)?;
    (choices.as_slice() == ["Off", "On"]).then_some(*current == 1)
}

/// Whether a node's name hides its type: "Pebble" on an Ico sphere, but not
/// "Distribute" on Distribute points on faces.
fn renamed(name: &str, label: &str) -> bool {
    let first = |text: &str| text.split_whitespace().next().unwrap_or("").to_lowercase();
    !name.is_empty() && first(name) != first(label)
}

/// The text of an open value field: highlighted while typing would replace
/// it, with a caret at its end otherwise.
fn typed_text(t: Colors, typing: &Typing) -> Div {
    let selected = typing.selected && !typing.text.is_empty();
    div()
        .when(selected, |d| d.bg(rgb(t.accent_soft)).rounded(px(2.)))
        .child(if selected {
            typing.text.clone()
        } else {
            format!("{}|", typing.text)
        })
}

/// A slider-style number field: fill for its share of the range, label at
/// the left and value at the right.
#[allow(clippy::too_many_arguments)]
fn number_field(
    t: Colors,
    z: f32,
    label: &'static str,
    value: f32,
    range: (f32, f32),
    typing: Option<&Typing>,
    hot: bool,
    whole: bool,
) -> Div {
    let (min, max) = range;
    let share = if (max - min).is_finite() && max > min {
        ((value - min) / (max - min)).clamp(0., 1.)
    } else {
        0.
    };
    div()
        .relative()
        .size_full()
        .rounded(px(4. * z))
        .bg(rgb(if hot { t.field_hover } else { t.field }))
        .border_1()
        .border_color(rgb(if typing.is_some() { t.focus } else { t.border }))
        .overflow_hidden()
        .when(typing.is_none() && share > 0., |d| {
            // A fill for the value's share of its range, brighter under the
            // pointer, with a firm edge where the value sits once the fill
            // is wide enough not to read as a text caret.
            d.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .w(relative(share))
                    .bg(tint(t.accent, if hot { 0.3 } else { 0.2 }))
                    .when(share > 0.06, |d| {
                        d.border_r(px((1.5 * z).max(1.)))
                            .border_color(tint(t.accent, if hot { 0.9 } else { 0.55 }))
                    }),
            )
        })
        .child(
            row()
                .absolute()
                .inset_0()
                .px(px(6. * z))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_color(rgb(t.text_muted))
                        .when(typing.is_none(), |d| d.child(label)),
                )
                .child(div().tabular().text_color(rgb(t.text)).child(match typing {
                    Some(typing) => typed_text(t, typing),
                    None if whole => {
                        div().child(typeset_minus(&format!("{}", value.round() as i64)))
                    }
                    None => div().child(format_value(value)),
                })),
        )
}

/// What a unit glyph in a socket label means, for its tooltip.
fn unit_note(label: &str) -> Option<String> {
    let name = label.strip_suffix(" °")?;
    Some(format!("{name} in degrees"))
}

fn row_element<K: EditorKind>(
    t: Colors,
    s: &Studio,
    graph: &NodeGraph<K>,
    node: &GraphNode<K>,
    slot: Row,
    width: f32,
) -> AnyElement {
    let z = s.material_editor.nodes.zoom;
    let label = match slot.kind {
        RowKind::Input(def) | RowKind::Vector(def) => Some(def.label),
        RowKind::Output(def) => Some(def.label),
        _ => None,
    };
    let row = div()
        .absolute()
        .left_0()
        .right_0()
        .top(px(slot.y * z))
        .h(px(slot.h * z));
    let body = row_body(t, s, graph, node, slot, width);
    match label.and_then(unit_note) {
        // Unit glyphs explain themselves on hover.
        Some(note) => row
            .id(ElementId::Name(
                format!("node-{}-row-{}", node.id, (slot.y * 10.) as i64).into(),
            ))
            .tooltip(tip(t, note, None))
            .child(body)
            .into_any_element(),
        None => row.child(body).into_any_element(),
    }
}

/// A check box for boolean inputs and Off/On settings.
fn check_box(t: Colors, z: f32, on: bool, hot: bool) -> Div {
    div()
        .size(px((12. * z).max(4.)))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(3. * z))
        .border_1()
        .border_color(rgb(if on || hot { t.accent } else { t.border_strong }))
        .bg(rgb(if on { t.accent } else { t.field }))
        .when(on, |d| {
            d.child(icon(Icon::Check, (10. * z).max(4.), t.overlay))
        })
}

/// A row's contents, positioned within the row.
fn row_body<K: EditorKind>(
    t: Colors,
    s: &Studio,
    graph: &NodeGraph<K>,
    node: &GraphNode<K>,
    slot: Row,
    width: f32,
) -> AnyElement {
    let view = &s.material_editor.nodes;
    let z = view.zoom;
    let container = div()
        .absolute()
        .left_0()
        .right_0()
        .top_0()
        .h(px(slot.h * z));
    // A control inset from the node's edges, vertically centred in a ROW.
    let control = |top: f32, height: f32| {
        div()
            .absolute()
            .left(px(INSET * z))
            .right(px(INSET * z))
            .top(px(top * z))
            .h(px(height * z))
    };
    let label_row = |label: SharedString, right: bool| {
        row()
            .absolute()
            .top_0()
            .h(px(ROW * z))
            .left(px(12. * z))
            .right(px(12. * z))
            .when(right, |d| d.justify_end())
            .overflow_hidden()
            .whitespace_nowrap()
            .child(label)
    };
    let typing = view.typing.as_ref();
    let typed_for = |target: ValueTarget| typing.filter(|typing| typing.target == target);
    match slot.kind {
        RowKind::Output(def) => container
            .child(label_row(graph.socket_label(&def).to_owned().into(), true))
            .into_any_element(),
        RowKind::Option(index) => {
            let options = node.kind.options();
            let (title, choices, current) = &options[index];
            if let Some(on) = switch_option(&node.kind, index) {
                // Off/On settings read as a labelled check box.
                return container
                    .child(
                        row()
                            .absolute()
                            .top_0()
                            .h(px(ROW * z))
                            .left(px(12. * z))
                            .right(px(12. * z))
                            .gap(px(6. * z))
                            .child(check_box(t, z, on, false))
                            .child(div().overflow_hidden().whitespace_nowrap().child(*title)),
                    )
                    .into_any_element();
            }
            let open = view
                .menu
                .as_ref()
                .is_some_and(|m| m.node == node.id && m.option == Some(index));
            // The setting's name at the left, its choice at the right.
            container
                .child(
                    control(2., ROW - 2.).child(
                        row()
                            .size_full()
                            .px(px(6. * z))
                            .gap(px(6. * z))
                            .rounded(px(4. * z))
                            .bg(rgb(t.control))
                            .border_1()
                            .border_color(rgb(if open { t.focus } else { t.border }))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_color(rgb(t.text_faint))
                                    .child(*title),
                            )
                            .child(
                                row()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .justify_end()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_color(rgb(t.text))
                                    .child(choices.get(*current).copied().unwrap_or("")),
                            )
                            .child(icon(Icon::ChevronDown, (11. * z).max(4.), t.text_faint)),
                    ),
                )
                .into_any_element()
        }
        RowKind::Object => {
            let open = view
                .menu
                .as_ref()
                .is_some_and(|m| m.node == node.id && m.option.is_none());
            let chosen = node
                .kind
                .object()
                .flatten()
                .and_then(|id| s.scene.object(id))
                .map(|object| object.name.clone());
            let missing = chosen.is_none();
            container
                .child(
                    control(2., ROW - 2.).child(
                        row()
                            .size_full()
                            .px(px(6. * z))
                            .gap(px(4. * z))
                            .rounded(px(4. * z))
                            .bg(rgb(t.control))
                            .border_1()
                            .border_color(rgb(if open {
                                t.focus
                            } else if missing {
                                t.warning
                            } else {
                                t.border
                            }))
                            .child(icon(Icon::Cube, (11. * z).max(4.), t.text_faint))
                            .child(
                                div()
                                    .flex_1()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_color(rgb(if missing { t.text_faint } else { t.text }))
                                    .child(chosen.unwrap_or_else(|| "Choose an object".into())),
                            )
                            .child(icon(Icon::ChevronDown, (11. * z).max(4.), t.text_faint)),
                    ),
                )
                .into_any_element()
        }
        RowKind::Preview => {
            let image = view.previews.get(&node.id).cloned();
            let h = node.kind.preview_height();
            container
                .child(
                    control(2., h)
                        .rounded(px(5. * z))
                        .overflow_hidden()
                        .bg(rgb(t.sunken))
                        .child(match image {
                            Some(image) => img(image).size_full().into_any_element(),
                            None => div().size_full().into_any_element(),
                        }),
                )
                .into_any_element()
        }
        RowKind::RampBar => {
            let (stops, interpolation) = node
                .kind
                .ramp()
                .map_or((Vec::new(), RampInterpolation::Linear), |(stops, mode)| {
                    (stops.to_vec(), mode)
                });
            let selected = view.ramp_stop.get(&node.id).copied().unwrap_or(0);
            let border = t.border_strong;
            let ring = t.text;
            container
                .child(
                    control(4., RAMP - 8.).child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| {
                                let bar_h = bounds.size.height * 0.6;
                                let steps = 64;
                                let w = bounds.size.width / steps as f32;
                                for i in 0..steps {
                                    let t = (i as f32 + 0.5) / steps as f32;
                                    let c = ramp_color(&stops, interpolation, t);
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(bounds.left() + w * i as f32, bounds.top()),
                                            size(w + px(0.5), bar_h),
                                        ),
                                        rgb(swatch([c[0], c[1], c[2]])),
                                    ));
                                }
                                window.paint_quad(
                                    fill(
                                        Bounds::new(bounds.origin, size(bounds.size.width, bar_h)),
                                        gpui::transparent_black(),
                                    )
                                    .border_widths(px(1.))
                                    .border_color(rgb(border)),
                                );
                                for (i, stop) in stops.iter().enumerate() {
                                    let x = bounds.left() + bounds.size.width * stop.position;
                                    let on = i == selected;
                                    // A tick through the bar and a swatch under it.
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(x - px(0.5), bounds.top()),
                                            size(px(1.), bar_h),
                                        ),
                                        tint(if on { ring } else { border }, 0.9),
                                    ));
                                    let side = (bounds.size.height - bar_h + px(3.)).min(px(12.));
                                    window.paint_quad(
                                        fill(
                                            Bounds::new(
                                                point(x - side / 2., bounds.bottom() - side),
                                                size(side, side),
                                            ),
                                            rgb(swatch([
                                                stop.color[0],
                                                stop.color[1],
                                                stop.color[2],
                                            ])),
                                        )
                                        .corner_radii(px(3.))
                                        .border_widths(px(if on { 2. } else { 1. }))
                                        .border_color(rgb(if on { ring } else { border })),
                                    );
                                }
                            },
                        )
                        .size_full(),
                    ),
                )
                .into_any_element()
        }
        RowKind::RampStop => {
            let stop = view.ramp_stop.get(&node.id).copied().unwrap_or(0);
            let color = node
                .kind
                .ramp()
                .and_then(|(stops, _)| stops.get(stop).map(|s| s.color))
                .unwrap_or([0., 0., 0., 1.]);
            let target = ValueTarget::RampPosition {
                node: node.id,
                stop,
            };
            let position = value_of(s, graph, target).unwrap_or(0.);
            let field_w = width - 2. * INSET - 40. - 50.;
            container
                .child(
                    div()
                        .absolute()
                        .left(px(INSET * z))
                        .top(px(3. * z))
                        .w(px(34. * z))
                        .h(px((ROW - 4.) * z))
                        .rounded(px(4. * z))
                        .border_1()
                        .border_color(rgb(t.border_strong))
                        .bg(rgb(swatch([color[0], color[1], color[2]]))),
                )
                .child(
                    div()
                        .absolute()
                        .left(px((INSET + 40.) * z))
                        .top(px(3. * z))
                        .w(px(field_w * z))
                        .h(px((ROW - 4.) * z))
                        .child(number_field(
                            t,
                            z,
                            "Pos",
                            position,
                            (0., 1.),
                            typed_for(target),
                            view.hover == Hit::Value(target),
                            false,
                        )),
                )
                .child(
                    row()
                        .absolute()
                        .right(px(INSET * z))
                        .top(px(3. * z))
                        .h(px((ROW - 4.) * z))
                        .gap(px(2. * z))
                        .child(
                            div()
                                .size(px(20. * z))
                                .rounded(px(4. * z))
                                .bg(rgb(t.control))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(icon(Icon::Plus, (11. * z).max(4.), t.text_muted)),
                        )
                        .child(
                            div()
                                .size(px(20. * z))
                                .rounded(px(4. * z))
                                .bg(rgb(t.control))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(icon(Icon::Minus, (11. * z).max(4.), t.text_muted)),
                        ),
                )
                .into_any_element()
        }
        RowKind::Group(group) => {
            let open = view.group_open(node.id, group);
            let linked = node
                .kind
                .inputs()
                .iter()
                .filter(|d| d.group == Some(group) && graph.link_into(node.id, d.name).is_some())
                .count();
            // A closed lobe says whether it is on, as the Material tab does.
            let weight = lobe_weight(&node.kind, group)
                .and_then(|name| value_of(s, graph, ValueTarget::Material(name)));
            let off = linked == 0 && weight.is_some_and(|w| w <= 0.);
            let summary: Option<(String, u32)> = if linked > 0 {
                Some((format!("{linked} linked"), t.accent_text))
            } else if open {
                None
            } else {
                weight.map(|w| {
                    if w <= 0. {
                        ("Off".to_owned(), t.text_faint)
                    } else {
                        (compact_value(w), t.text_muted)
                    }
                })
            };
            container
                .border_t_1()
                .border_color(rgb(t.hairline))
                .child(
                    row()
                        .absolute()
                        .inset_0()
                        .px(px(8. * z))
                        .gap(px(4. * z))
                        .child(icon(
                            if open {
                                Icon::ChevronDown
                            } else {
                                Icon::ChevronRight
                            },
                            (11. * z).max(4.),
                            t.text_faint,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .font_weight(WEIGHT_MEDIUM)
                                .text_color(rgb(if off { t.text_faint } else { t.text }))
                                .child(group),
                        )
                        .when_some(summary, |d, (text, ink)| {
                            d.child(div().tabular().text_color(rgb(ink)).child(text))
                        }),
                )
                .into_any_element()
        }
        RowKind::Input(def) => {
            let linked = graph.link_into(node.id, def.name).is_some();
            if linked {
                let count = graph
                    .links
                    .iter()
                    .filter(|l| l.to == node.id && l.input == def.name)
                    .count();
                let label = if count > 1 {
                    format!("{} · {count} links", def.label)
                } else {
                    def.label.to_owned()
                };
                return container
                    .child(label_row(label.into(), false))
                    .into_any_element();
            }
            let material_input = matches!(def.fallback, Fallback::Material);
            match (def.ty, def.fallback) {
                (SocketType::Boolean, Fallback::Value(_)) => {
                    let on = node.value(def.name).is_some_and(|v| v.float() > 0.5);
                    let hot = view.hover == Hit::Toggle(node.id, def.name);
                    container
                        .child(
                            row()
                                .absolute()
                                .top_0()
                                .h(px(ROW * z))
                                .left(px(12. * z))
                                .right(px(12. * z))
                                .gap(px(6. * z))
                                .child(check_box(t, z, on, hot))
                                .child(
                                    div().overflow_hidden().whitespace_nowrap().child(def.label),
                                ),
                        )
                        .into_any_element()
                }
                (SocketType::Float | SocketType::Integer, Fallback::Value(_))
                | (SocketType::Float, Fallback::Material) => {
                    let target = if material_input {
                        ValueTarget::Material(def.name)
                    } else {
                        ValueTarget::Input {
                            node: node.id,
                            input: def.name,
                            component: None,
                        }
                    };
                    let value = value_of(s, graph, target).unwrap_or(0.);
                    container
                        .child(control(2., ROW - 4.).child(number_field(
                            t,
                            z,
                            def.label,
                            value,
                            (def.min, def.max),
                            typed_for(target),
                            view.hover == Hit::Value(target),
                            def.ty == SocketType::Integer,
                        )))
                        .into_any_element()
                }
                (SocketType::Color, Fallback::Value(_) | Fallback::Material) => {
                    let target = if material_input {
                        ColorTarget::Material(def.name)
                    } else {
                        ColorTarget::Input {
                            node: node.id,
                            input: def.name,
                        }
                    };
                    let color = s.color_of(target).unwrap_or([0.; 3]);
                    let open = s
                        .material_editor
                        .color
                        .as_ref()
                        .is_some_and(|c| c.target == target);
                    container
                        .child(label_row(def.label.into(), false))
                        .child(
                            div()
                                .absolute()
                                .right(px(INSET * z))
                                .top(px(3. * z))
                                .w(px(((width - 2. * INSET) * 0.48) * z))
                                .h(px((ROW - 6.) * z))
                                .rounded(px(4. * z))
                                .border_1()
                                .border_color(rgb(if open { t.focus } else { t.border_strong }))
                                .bg(rgb(swatch(color))),
                        )
                        .into_any_element()
                }
                // An implicit input names what it reads when unlinked,
                // unless that is its own name ("Normal" reads the normal).
                (_, Fallback::Coord(coord)) => container
                    .child(label_row(def.label.into(), false))
                    .when(!coord.label().eq_ignore_ascii_case(def.label), |d| {
                        d.child(
                            row()
                                .absolute()
                                .top_0()
                                .h(px(ROW * z))
                                .right(px(12. * z))
                                .text_color(rgb(t.text_faint))
                                .child(coord.label()),
                        )
                    })
                    .into_any_element(),
                _ => container
                    .child(label_row(def.label.into(), false))
                    .into_any_element(),
            }
        }
        RowKind::Vector(def) => {
            let degrees = unit_note(def.label).is_some();
            let mut fields = row()
                .absolute()
                .left(px(INSET * z))
                .right(px(INSET * z))
                .top(px((ROW + 1.) * z))
                .h(px((ROW - 4.) * z))
                .gap(px(2. * z));
            for (component, axis) in AXIS_COLORS.into_iter().enumerate() {
                let target = ValueTarget::Input {
                    node: node.id,
                    input: def.name,
                    component: Some(component),
                };
                let value = value_of(s, graph, target).unwrap_or(0.);
                let typing = typed_for(target);
                let hot = view.hover == Hit::Value(target);
                fields = fields.child(
                    div()
                        .relative()
                        .flex_1()
                        .h_full()
                        .rounded(px(4. * z))
                        .bg(rgb(if hot { t.field_hover } else { t.field }))
                        .border_1()
                        .border_color(rgb(if typing.is_some() { t.focus } else { t.border }))
                        .overflow_hidden()
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .top_0()
                                .bottom_0()
                                .w(px((2. * z).max(1.)))
                                .bg(rgb(axis)),
                        )
                        .child(
                            row()
                                .absolute()
                                .inset_0()
                                .justify_center()
                                .tabular()
                                .text_color(rgb(t.text))
                                .child(match typing {
                                    Some(typing) => typed_text(t, typing),
                                    None if degrees => {
                                        div().child(format!("{}°", compact_value(value)))
                                    }
                                    None => div().child(compact_value(value)),
                                }),
                        ),
                );
            }
            container
                .child(label_row(def.label.into(), false))
                .child(fields)
                .into_any_element()
        }
    }
}

fn search_popover<K: EditorKind>(
    t: Colors,
    s: &Studio,
    cx: &mut Context<Studio>,
) -> Option<AnyElement> {
    let view = &s.material_editor.nodes;
    let search = view.search.as_ref()?;
    let results = search_results::<K>(&search.query);
    let start = search.index.saturating_sub(RESULTS - 1);
    let mut list = col().gap(px(1.));
    for (index, kind) in results.iter().enumerate().skip(start).take(RESULTS) {
        let kind = kind.clone();
        let on = index == search.index;
        let category = kind.category();
        list = list.child(
            row()
                .id(("node-result", index))
                .h(px(H_MD))
                .px(px(SP_2))
                .gap(px(SP_2))
                .rounded(px(R_SM))
                .cursor_pointer()
                .when(on, |d| d.bg(rgb(t.accent_soft)))
                .hover(|d| d.bg(rgb(t.control_hover)))
                .child(dot(category_color(category), 8.))
                .child(
                    div()
                        .flex_1()
                        .text_size(px(TEXT_MD))
                        .text_color(rgb(if on { t.accent_text } else { t.text }))
                        .child(kind.label()),
                )
                .child(
                    div()
                        .text_size(px(TEXT_SM))
                        .text_color(rgb(t.text_faint))
                        .child(category.label()),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |s, _, window, cx| {
                        cx.stop_propagation();
                        let Some(search) = s.material_editor.nodes.search.take() else {
                            return;
                        };
                        s.add_node::<K>(kind.clone(), search.at, search.connect, cx);
                        window.focus(&s.material_editor.nodes.focus, cx);
                        cx.notify();
                    }),
                ),
        );
    }
    if results.is_empty() {
        list = list.child(
            div()
                .px(px(SP_2))
                .py(px(SP_2))
                .text_size(px(TEXT_MD))
                .text_color(rgb(t.text_faint))
                .child("No node matches"),
        );
    }
    let card = popover(t)
        .id("node-search")
        .w(px(320.))
        .gap(px(SP_1))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            row()
                .h(px(H_LG))
                .px(px(SP_2))
                .gap(px(SP_2))
                .rounded(px(R_SM))
                .bg(rgb(t.field))
                .border_1()
                .border_color(rgb(t.focus))
                .child(icon(Icon::Search, ICON_SM, t.text_faint))
                .child(
                    div()
                        .flex_1()
                        .text_size(px(TEXT_MD))
                        .text_color(rgb(if search.query.is_empty() {
                            t.text_faint
                        } else {
                            t.text
                        }))
                        .child(if search.query.is_empty() {
                            "Search nodes".to_string()
                        } else {
                            format!("{}|", search.query)
                        }),
                )
                .child(
                    div()
                        .text_size(px(TEXT_SM))
                        .text_color(rgb(t.text_faint))
                        .child(if search.connect.is_some() {
                            "Connects the new link"
                        } else {
                            crate::platform_shortcut("Return adds", "Enter adds")
                        }),
                ),
        )
        .child(list);
    Some(
        deferred(
            anchored()
                .position(view.window(search.screen))
                .snap_to_window_with_margin(px(8.))
                .child(card),
        )
        .with_priority(2)
        .into_any_element(),
    )
}

fn option_menu<K: EditorKind>(
    t: Colors,
    s: &Studio,
    graph: &NodeGraph<K>,
    cx: &mut Context<Studio>,
) -> Option<AnyElement> {
    let view = &s.material_editor.nodes;
    let menu = view.menu.as_ref()?;
    let node = graph.node(menu.node)?;
    let Some(option) = menu.option else {
        return object_menu(t, s, node, menu, cx);
    };
    let options = node.kind.options();
    let (title, choices, current) = options.get(option)?.clone();
    let id = menu.node;
    let mut card = popover(t)
        .id("node-option-menu")
        .min_w(px(160.))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .px(px(SP_2))
                .pt(px(SP_1))
                .pb(px(2.))
                .text_size(px(TEXT_SM))
                .text_color(rgb(t.text_faint))
                .child(title),
        );
    for (index, choice) in choices.into_iter().enumerate() {
        card = card.child(
            row()
                .id(("node-option", index))
                .h(px(H_SM + 2.))
                .px(px(SP_2))
                .gap(px(SP_2))
                .rounded(px(R_SM))
                .cursor_pointer()
                .hover(|d| d.bg(rgb(t.control_hover)))
                .text_size(px(TEXT_MD))
                .text_color(rgb(t.text))
                .child(div().w(px(ICON_SM)).when(index == current, |d| {
                    d.child(icon(Icon::Check, ICON_SM, t.accent_text))
                }))
                .child(choice)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |s, _, window, cx| {
                        cx.stop_propagation();
                        s.set_node_option::<K>(id, option, index, cx);
                        window.focus(&s.material_editor.nodes.focus, cx);
                    }),
                ),
        );
    }
    Some(
        deferred(
            anchored()
                .position(view.window(menu.screen))
                .snap_to_window_with_margin(px(8.))
                .child(card),
        )
        .with_priority(2)
        .into_any_element(),
    )
}

/// The objects a node can read: meshes other than the one the graph is on.
fn object_menu<K: EditorKind>(
    t: Colors,
    s: &Studio,
    node: &GraphNode<K>,
    menu: &OptionMenu,
    cx: &mut Context<Studio>,
) -> Option<AnyElement> {
    let current = node.kind.object()?;
    let owner = s.geometry_target().map(|(object, _)| object);
    let id = node.id;
    let mut card = popover(t)
        .id("node-object-menu")
        .min_w(px(180.))
        .max_h(px(280.))
        .overflow_y_scroll()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .px(px(SP_2))
                .pt(px(SP_1))
                .pb(px(2.))
                .text_size(px(TEXT_SM))
                .text_color(rgb(t.text_faint))
                .child("Object"),
        );
    let candidates: Vec<(u64, String)> = s
        .scene
        .objects
        .iter()
        .filter(|object| Some(object.id) != owner && object.data.is_editable_mesh())
        .map(|object| (object.id, object.name.clone()))
        .collect();
    if candidates.is_empty() {
        card = card.child(
            div()
                .px(px(SP_2))
                .py(px(SP_1))
                .text_size(px(TEXT_MD))
                .text_color(rgb(t.text_faint))
                .child("Add another mesh object to read"),
        );
    }
    for (index, (object, name)) in candidates.into_iter().enumerate() {
        card = card.child(
            row()
                .id(("node-object", index))
                .h(px(H_SM + 2.))
                .px(px(SP_2))
                .gap(px(SP_2))
                .rounded(px(R_SM))
                .cursor_pointer()
                .hover(|d| d.bg(rgb(t.control_hover)))
                .text_size(px(TEXT_MD))
                .text_color(rgb(t.text))
                .child(div().w(px(ICON_SM)).when(current == Some(object), |d| {
                    d.child(icon(Icon::Check, ICON_SM, t.accent_text))
                }))
                .child(name)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |s, _, window, cx| {
                        cx.stop_propagation();
                        s.set_node_object::<K>(id, Some(object), cx);
                        window.focus(&s.material_editor.nodes.focus, cx);
                    }),
                ),
        );
    }
    let view = &s.material_editor.nodes;
    Some(
        deferred(
            anchored()
                .position(view.window(menu.screen))
                .snap_to_window_with_margin(px(8.))
                .child(card),
        )
        .with_priority(2)
        .into_any_element(),
    )
}

/// `graph` with copies of the nodes `ids`, and the ids of the copies; or why
/// there are none, for the status bar.
fn with_copies<K: EditorKind>(
    graph: &NodeGraph<K>,
    ids: &[u32],
) -> Result<(NodeGraph<K>, Vec<u32>), String> {
    let mut graph = graph.clone();
    let copies = graph
        .duplicate(ids, [2. * GRID, 2. * GRID])
        .map_err(|error| format!("{error:#}"))?;
    if copies.is_empty() {
        return Err("The output node cannot be duplicated".into());
    }
    Ok((graph, copies))
}

/// Pick `choice` in dropdown `option` of a node. Its wires follow, since a
/// choice may hide the output they start from.
fn choose_option<K: EditorKind>(graph: &mut NodeGraph<K>, node: u32, option: usize, choice: usize) {
    if let Some(mut kind) = graph.node(node).map(|n| n.kind.clone()) {
        kind.set_option(option, choice);
        graph.set_node_kind(node, kind);
    }
}

#[cfg(test)]
mod studio_tests;

#[cfg(test)]
mod tests {
    use super::{
        GRID, GeoNodeKind, GraphKind, NodeKind, RampInterpolation, RampStop, ShaderGraph,
        choose_option, ramp_color, search_results, with_copies,
    };
    use supersolid_core::shader_graph::{MAX_NODES, VectorOp};

    #[test]
    fn duplicates_stay_inside_the_limits_and_leave_out_the_output() {
        let mut graph = ShaderGraph::new_default();
        let ids: Vec<u32> = (0..70)
            .map(|_| graph.add_node(NodeKind::Value, [0., 0.]))
            .collect();
        let (copied, copies) = with_copies(&graph, &ids[..2]).unwrap();
        assert_eq!(copies.len(), 2);
        assert_eq!(copied.nodes.len(), graph.nodes.len() + 2);
        assert_eq!(
            copied.node(copies[1]).unwrap().position,
            [2. * GRID, 2. * GRID]
        );
        let message = with_copies(&graph, &ids).unwrap_err();
        assert!(
            message.contains(&format!("at most {MAX_NODES} nodes")),
            "{message}"
        );
        let output = graph
            .nodes
            .iter()
            .find(|n| matches!(n.kind, NodeKind::MaterialOutput))
            .unwrap()
            .id;
        assert_eq!(
            with_copies(&graph, &[output]).unwrap_err(),
            "The output node cannot be duplicated"
        );
    }

    #[test]
    fn choosing_an_option_moves_wires_off_the_output_it_hides() {
        let mut graph = ShaderGraph::new_default();
        let surface = graph.surface_node().unwrap();
        let vector = graph.add_node(NodeKind::VectorMath { op: VectorOp::Dot }, [0., 0.]);
        graph
            .connect(vector, "value", surface, "specular_roughness")
            .unwrap();
        let (_, labels, _) = NodeKind::VectorMath { op: VectorOp::Dot }.options()[0].clone();
        let add = labels.iter().position(|label| *label == "Add").unwrap();
        choose_option(&mut graph, vector, 0, add);
        assert_eq!(
            graph.node(vector).unwrap().kind,
            NodeKind::VectorMath { op: VectorOp::Add }
        );
        let wire = graph.link_into(surface, "specular_roughness").unwrap();
        assert_eq!((wire.from, wire.output.as_str()), (vector, "vector"));
        // A node that is gone, as after an undo with the menu open.
        choose_option(&mut graph, 9999, 0, 0);
    }

    #[test]
    fn search_ranks_label_prefixes_first() {
        let results = search_results::<NodeKind>("noi");
        assert_eq!(results.first().map(|k| k.label()), Some("Noise texture"));
        assert!(
            search_results::<NodeKind>("cells")
                .iter()
                .any(|k| k.id() == "voronoi")
        );
        assert!(search_results::<NodeKind>("zzzz").is_empty());
        assert!(
            !search_results::<NodeKind>("")
                .iter()
                .any(|k| matches!(k, NodeKind::MaterialOutput))
        );
    }

    #[test]
    fn geometry_search_offers_geometry_nodes_but_not_the_output() {
        let scatter = search_results::<GeoNodeKind>("distribute");
        assert_eq!(
            scatter.first().map(|k| k.id()),
            Some("distribute_points_on_faces")
        );
        assert!(
            search_results::<GeoNodeKind>("instance")
                .iter()
                .any(|k| k.id() == "instance_on_points")
        );
        assert!(
            !search_results::<GeoNodeKind>("")
                .iter()
                .any(|k| matches!(k, GeoNodeKind::GroupOutput))
        );
    }

    #[test]
    fn renamed_nodes_show_their_type() {
        assert!(super::renamed("Pebble", "Ico sphere"));
        assert!(!super::renamed("Distribute", "Distribute points on faces"));
        assert!(!super::renamed("Random scale", "Random value"));
        assert!(!super::renamed("", "Math"));
    }

    #[test]
    fn ramp_colors_interpolate_between_stops() {
        let stops = vec![
            RampStop {
                position: 0.,
                color: [0., 0., 0., 1.],
            },
            RampStop {
                position: 1.,
                color: [1., 1., 1., 1.],
            },
        ];
        assert_eq!(ramp_color(&stops, RampInterpolation::Linear, 0.5)[0], 0.5);
        assert_eq!(ramp_color(&stops, RampInterpolation::Constant, 0.5)[0], 0.);
    }
}
