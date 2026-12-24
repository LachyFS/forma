//! The modifier cage in Edit mode: the base mesh's wire drawn over the
//! evaluated surface, and element picking against the base mesh so every
//! index refers to the data the tools change.
use crate::app::{EditMode, Studio};
use crate::cad_tools::pick::PickIndex;
use crate::viewport::{mouse_point, project, visible_in_query};
use glam::{Vec2, Vec3};
use gpui::{Bounds, Pixels, Point};
use std::{cell::RefCell, rc::Rc};
use supersolid_core::{EvalMode, MeshElement, MeshInstance, MeshTopology, Scene};

/// Pixels within which the pointer picks an edge or vertex.
pub(crate) const PICK_PIXELS: f32 = 12.;
/// Samples per edge when clipping the cage wire to what the camera sees.
const EDGE_SAMPLES: usize = 6;
/// Above this many edges the wire is drawn unclipped (it would cost too
/// many visibility rays per view change).
const CLIP_LIMIT: usize = 6000;
/// With vertices closer than this on screen, in pixels, the wire is left out:
/// its lines would cover the surface.
const WIRE_SPACING: f32 = 5.;
/// Below this spacing on screen, in pixels, vertex dots in Edge mode and face
/// dots are left out: they would read as a texture, not as things to pick.
pub(super) const EDGE_DOT_SPACING: f32 = 14.;
pub(super) const FACE_DOT_SPACING: f32 = 18.;
/// From this part of those limits on, the points are traced and the painter,
/// which then knows the real spacing, decides: up to half of the points that
/// face the camera may be hidden behind something.
const TRACE_FROM: f32 = std::f32::consts::FRAC_1_SQRT_2;
/// Above this many vertices or faces the dots are left out: one ray each
/// per view change, and at that density they would read as a texture.
const DOT_LIMIT: usize = 20_000;

/// The visible cage in world space: the wire (only while modifiers change
/// the surface, otherwise the GPU wireframe draws the edges), the dots that
/// make the editable elements read as handles, and the marked edges.
#[derive(Default)]
pub(crate) struct CageWire {
    /// Visible pieces of cage edges.
    pub runs: Vec<[Vec3; 2]>,
    /// Pieces hidden behind the evaluated surface, drawn faintly.
    pub hidden: Vec<[Vec3; 2]>,
    /// The wire was too dense to clip; drawn without its halo.
    pub unclipped: bool,
    /// Visible vertices (Vertex and Edge mode), by index.
    pub vertices: Vec<(u32, Vec3)>,
    /// Visible face centers (Face mode), by face.
    pub faces: Vec<(usize, Vec3)>,
    /// Visible seams and sharp edges.
    pub seams: Vec<[Vec3; 2]>,
    pub sharp: Vec<[Vec3; 2]>,
}

/// Which parts of the cage the camera sees, by element, so the same parts can
/// follow a drag without new visibility rays.
#[derive(Default)]
pub(crate) struct VisibleCage {
    /// Pieces of edges, as the stretch between two fractions of the edge, and
    /// whether each is in view.
    pieces: Vec<([u32; 2], [f32; 2], bool)>,
    unclipped: bool,
    vertices: Vec<u32>,
    faces: Vec<usize>,
    seams: Vec<[u32; 2]>,
    sharp: Vec<[u32; 2]>,
}

/// What a view of the edited mesh depends on.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct ViewKey {
    revision: u64,
    camera: supersolid_core::Camera,
    bounds: Bounds<Pixels>,
    object: u64,
}

#[derive(Clone, Copy, PartialEq)]
struct CageKey {
    view: ViewKey,
    mode: EditMode,
    /// Placed from what was visible when this drag began.
    dragging: bool,
}

struct CachedCage {
    key: CageKey,
    /// Vertices and faces, to notice another mesh under the same key.
    size: [usize; 2],
    visible: Rc<VisibleCage>,
    wire: Rc<CageWire>,
}

/// World-space lines split into visible and hidden pieces for one view.
pub(crate) type ClippedLines = RefCell<Option<(ViewKey, Rc<[Vec<[Vec3; 2]>; 2]>)>>;

/// What the overlay and picking derive from the edited mesh, each rebuilt
/// only when the mesh, or for the screen positions the view, changes.
#[derive(Default)]
pub(crate) struct CageCache {
    cage: RefCell<Option<CachedCage>>,
    topology: RefCell<Option<(u64, u64, Rc<MeshTopology>)>>,
    screen: RefCell<Option<(ViewKey, Rc<ScreenIndex>)>>,
    surface: RefCell<Option<(u64, Rc<PickIndex>)>>,
}

impl CageCache {
    /// The scene went from revision `from` to `to` without moving the cage
    /// or the surface that hides it, so all of this still holds.
    pub(crate) fn keep(&mut self, from: u64, to: u64) {
        let cage = self.cage.get_mut().as_mut();
        let topology = self.topology.get_mut().as_mut();
        let screen = self.screen.get_mut().as_mut();
        let surface = self.surface.get_mut().as_mut();
        for revision in [
            cage.map(|cached| &mut cached.key.view.revision),
            topology.map(|(revision, ..)| revision),
            screen.map(|(key, _)| &mut key.revision),
            surface.map(|(revision, _)| revision),
        ]
        .into_iter()
        .flatten()
        .filter(|revision| **revision == from)
        {
            *revision = to;
        }
    }

    /// What is cached now: the wire, the adjacency, the screen index and the
    /// picking surface.
    #[cfg(test)]
    pub(crate) fn held(&self) -> [Option<Rc<dyn std::any::Any>>; 4] {
        let cage = self.cage.borrow();
        let topology = self.topology.borrow();
        let screen = self.screen.borrow();
        let surface = self.surface.borrow();
        [
            cage.as_ref().map(|cached| cached.wire.clone() as _),
            topology
                .as_ref()
                .map(|(.., topology)| topology.clone() as _),
            screen.as_ref().map(|(_, index)| index.clone() as _),
            surface.as_ref().map(|(_, index)| index.clone() as _),
        ]
    }
}

/// Whether `object` has a modifier that changes what the viewport shows, so
/// Edit mode must draw the cage separately from the surface.
pub(crate) fn has_viewport_modifiers(scene: &Scene, object: u64) -> bool {
    scene
        .object_modifiers(object)
        .is_some_and(|stack| stack.iter().any(|m| m.is_active(EvalMode::Viewport)))
}

/// Split the line from `a` to `b` where occluders hide it, by sampling: each
/// piece as the stretch between two fractions of the line, and whether the
/// camera sees it. `in_view` tests one point.
fn clip_line(
    in_view: impl Fn(Vec3) -> bool,
    a: Vec3,
    b: Vec3,
    mut piece: impl FnMut([f32; 2], bool),
) {
    let step = 1. / EDGE_SAMPLES as f32;
    let seen = |i: usize| in_view(a.lerp(b, i as f32 * step));
    let (mut start, mut state) = (0., seen(0));
    for i in 1..=EDGE_SAMPLES {
        let next = seen(i);
        if next != state {
            // Halfway between the samples that disagree.
            let middle = (i as f32 - 0.5) * step;
            piece([start, middle], state);
            (start, state) = (middle, next);
        }
    }
    piece([start, 1.], state);
}

/// Whether `point`, on or near a surface, is in view: tested half a pixel
/// toward the eye, so a vertex at a grazing angle is not hidden by the faces
/// that meet at it.
fn dot_visible(
    camera: supersolid_core::Camera,
    in_view: impl Fn(Vec3) -> bool,
    point: Vec3,
    pixel: f32,
) -> bool {
    let view = camera.view_matrix();
    let depth = -view.transform_point3(point).z;
    if depth <= 0. {
        return false;
    }
    let (toward, reach) = if camera.orthographic {
        (view.inverse().z_axis.truncate(), camera.distance)
    } else {
        ((camera.position() - point).normalize_or_zero(), depth)
    };
    in_view(point + toward * (reach * pixel * 0.5))
}

/// The typical distance between `points` on screen: the side of the square
/// each would get if they shared their bounding box evenly.
pub(super) fn screen_spacing(points: impl Iterator<Item = Point<Pixels>>) -> f32 {
    let (mut low, mut high, mut count) = (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN), 0usize);
    for p in points {
        let p = mouse_point(p);
        low = low.min(p);
        high = high.max(p);
        count += 1;
    }
    if count < 2 {
        return f32::MAX;
    }
    let extent = (high - low).max(Vec2::ONE);
    (extent.x * extent.y / count as f32).sqrt()
}

/// [`screen_spacing`] of the points the camera sees, estimated before a ray is
/// spent on each: of those whose surface faces it, or of all of them where
/// that is wider, as on a sheet seen from behind.
fn spacing_in_view(points: &[(Point<Pixels>, bool)]) -> f32 {
    let all = screen_spacing(points.iter().map(|(p, _)| *p));
    let facing = screen_spacing(points.iter().filter(|(_, facing)| *facing).map(|(p, _)| *p));
    // Fewer than two have no spacing.
    if facing == f32::MAX {
        all
    } else {
        facing.max(all)
    }
}

/// Which faces of a cage show their front to the camera, told in object space
/// so that a mirrored object needs no special case.
struct FacingCamera<'a> {
    mesh: &'a supersolid_core::Mesh,
    /// The camera's position, or for a parallel view the direction to it.
    eye: Vec3,
    parallel: bool,
}

impl<'a> FacingCamera<'a> {
    fn new(camera: supersolid_core::Camera, cage: &MeshInstance<'a>) -> Self {
        let inverse = cage.world_transform.inverse();
        let parallel = camera.orthographic;
        Self {
            mesh: cage.mesh,
            eye: if parallel {
                inverse.transform_vector3(camera.view_matrix().inverse().z_axis.truncate())
            } else {
                inverse.transform_point3(camera.position())
            },
            parallel,
        }
    }

    fn face(&self, face: usize) -> bool {
        let Some(&corner) = self.mesh.faces[face].first() else {
            return false;
        };
        let toward = if self.parallel {
            self.eye
        } else {
            self.eye - self.mesh.positions[corner as usize]
        };
        self.mesh.face_normal(face).dot(toward) > 0.
    }
}

/// What the camera sees of `cage`, whose adjacency is `topology`: the wire
/// when `wire` is set, the dots for `mode` where they are not too dense to
/// draw, and the marked edges. `in_view` tests one point, and is not called
/// when there is nothing to test.
pub(crate) fn visible_cage(
    camera: supersolid_core::Camera,
    in_view: &dyn Fn(Vec3) -> bool,
    cage: &MeshInstance,
    topology: &MeshTopology,
    mode: EditMode,
    wire: bool,
    bounds: Bounds<Pixels>,
) -> VisibleCage {
    let mut visible = VisibleCage::default();
    let height = f32::from(bounds.size.height).max(1.);
    let aspect = f32::from(bounds.size.width) / height;
    let matrix = camera.projection_matrix(aspect) * camera.view_matrix();
    let pixel = (camera.fov_y * 0.5).tan() * 2. / height;
    let count = cage.mesh.positions.len();
    let world = |i: u32| {
        cage.world_transform
            .transform_point3(cage.mesh.positions[i as usize])
    };
    // Only vertices some face uses: stray points are not handles.
    let used = |i: u32| !topology.vertex_edges(i).is_empty();
    // Each point's place on screen and whether its surface faces the camera.
    let spacing = |points: &mut dyn Iterator<Item = (Vec3, bool)>| {
        let points: Vec<(Point<Pixels>, bool)> = points
            .filter_map(|(p, facing)| Some((project(p, matrix, bounds)?, facing)))
            .collect();
        spacing_in_view(&points)
    };
    let facing = FacingCamera::new(camera, cage);
    let vertex_spacing = if count <= DOT_LIMIT && (wire || mode == EditMode::Edge) {
        let mut front = vec![false; count];
        for (f, face) in cage.mesh.faces.iter().enumerate() {
            if facing.face(f) {
                face.iter().for_each(|&i| front[i as usize] = true);
            }
        }
        spacing(
            &mut (0..count as u32)
                .filter(|&i| used(i))
                .map(|i| (world(i), front[i as usize])),
        )
    } else if wire {
        // Too many for a closer look: about half face the camera.
        std::f32::consts::SQRT_2
            * spacing(
                &mut (0..count as u32)
                    .filter(|&i| used(i))
                    .map(|i| (world(i), true)),
            )
    } else {
        f32::MAX
    };
    if wire && vertex_spacing >= WIRE_SPACING {
        visible.unclipped = topology.edge_count() > CLIP_LIMIT;
        for &[a, b] in topology.edges() {
            if a as usize >= count || b as usize >= count {
                continue;
            }
            if visible.unclipped {
                visible.pieces.push(([a, b], [0., 1.], true));
            } else {
                clip_line(in_view, world(a), world(b), |stretch, seen| {
                    visible.pieces.push(([a, b], stretch, seen))
                });
            }
        }
    }
    let dots = match mode {
        EditMode::Vertex => true,
        EditMode::Edge => vertex_spacing >= EDGE_DOT_SPACING * TRACE_FROM,
        _ => false,
    };
    if dots && count <= DOT_LIMIT {
        visible.vertices = (0..count as u32)
            .filter(|&i| used(i) && dot_visible(camera, in_view, world(i), pixel))
            .collect();
    }
    if mode == EditMode::Face && cage.mesh.faces.len() <= DOT_LIMIT {
        let centers: Vec<Option<Vec3>> = cage
            .mesh
            .faces
            .iter()
            .map(|face| face_center(face, world))
            .collect();
        let estimate = spacing(
            &mut centers
                .iter()
                .enumerate()
                .filter_map(|(f, center)| Some(((*center)?, facing.face(f)))),
        );
        if estimate >= FACE_DOT_SPACING * TRACE_FROM {
            visible.faces = (0..centers.len())
                .filter(|&f| centers[f].is_some_and(|p| dot_visible(camera, in_view, p, pixel)))
                .collect();
        }
    }
    let marked = |edges: &std::collections::BTreeSet<[u32; 2]>| {
        edges
            .iter()
            .filter(|[a, b]| {
                (*a as usize) < count
                    && (*b as usize) < count
                    && in_view(world(*a).lerp(world(*b), 0.5))
            })
            .copied()
            .collect()
    };
    visible.seams = marked(&cage.mesh.attributes.seams);
    visible.sharp = marked(&cage.mesh.attributes.sharp_edges);
    visible
}

fn face_center(face: &[u32], world: impl Fn(u32) -> Vec3) -> Option<Vec3> {
    (!face.is_empty()).then(|| face.iter().map(|&i| world(i)).sum::<Vec3>() / face.len() as f32)
}

impl VisibleCage {
    /// The visible parts where the elements of `cage` are now.
    pub(crate) fn place(&self, cage: &MeshInstance) -> CageWire {
        let world = |i: u32| {
            cage.world_transform
                .transform_point3(cage.mesh.positions[i as usize])
        };
        let mut wire = CageWire {
            unclipped: self.unclipped,
            vertices: self.vertices.iter().map(|&i| (i, world(i))).collect(),
            faces: self
                .faces
                .iter()
                .filter_map(|&f| Some((f, face_center(&cage.mesh.faces[f], world)?)))
                .collect(),
            seams: self.seams.iter().map(|edge| edge.map(world)).collect(),
            sharp: self.sharp.iter().map(|edge| edge.map(world)).collect(),
            ..Default::default()
        };
        for (edge, stretch, seen) in &self.pieces {
            let [a, b] = edge.map(world);
            let piece = stretch.map(|t| a.lerp(b, t));
            if *seen {
                wire.runs.push(piece);
            } else {
                wire.hidden.push(piece);
            }
        }
        wire
    }
}

/// Where the cage's vertices and edges fall on screen, sorted into square
/// cells, so a pointer move looks only at what is near it.
pub(crate) struct ScreenIndex {
    columns: usize,
    rows: usize,
    origin: Vec2,
    /// Window positions of the vertices, where they project at all.
    points: Vec<Option<Vec2>>,
    /// Topology edges crossing each cell, and vertices in it.
    edges: Vec<Vec<u32>>,
    vertices: Vec<Vec<u32>>,
}

impl ScreenIndex {
    /// At least the pick distance, so a pick never looks past the cells
    /// around the pointer's own.
    const CELL: f32 = 24.;

    fn new(cage: &MeshInstance, topology: &MeshTopology, key: &ViewKey) -> Self {
        let size = mouse_point(gpui::point(key.bounds.size.width, key.bounds.size.height));
        let matrix =
            key.camera.projection_matrix(size.x / size.y.max(1.)) * key.camera.view_matrix();
        let points: Vec<Option<Vec2>> = cage
            .mesh
            .positions
            .iter()
            .map(|p| {
                project(
                    cage.world_transform.transform_point3(*p),
                    matrix,
                    key.bounds,
                )
                .map(mouse_point)
            })
            .collect();
        let columns = (size.x.max(1.) / Self::CELL).ceil() as usize;
        let rows = (size.y.max(1.) / Self::CELL).ceil() as usize;
        let mut index = Self {
            columns,
            rows,
            origin: mouse_point(key.bounds.origin),
            points: Vec::new(),
            edges: vec![Vec::new(); columns * rows],
            vertices: vec![Vec::new(); columns * rows],
        };
        for (i, point) in points.iter().enumerate() {
            if let Some(point) = point {
                for cell in index.cells(*point, *point) {
                    index.vertices[cell].push(i as u32);
                }
            }
        }
        for (e, &[a, b]) in topology.edges().iter().enumerate() {
            let ends = [a, b].map(|i| points.get(i as usize).copied().flatten());
            if let [Some(a), Some(b)] = ends {
                index.add_edge(e as u32, a, b);
            }
        }
        index.points = points;
        index
    }

    /// The cells of the viewport that overlap the box from `low` to `high`.
    fn cells(&self, low: Vec2, high: Vec2) -> impl Iterator<Item = usize> + use<> {
        let cell = |p: Vec2| (p - self.origin) / Self::CELL;
        let (low, high) = (cell(low), cell(high));
        // Float to integer casts saturate, so far off screen stays outside.
        let range = |low: f32, high: f32, count: usize| {
            let from = low.floor().max(0.) as usize;
            let to = if high < 0. {
                0
            } else {
                high.floor() as usize + 1
            };
            from..to.min(count).max(from.min(count))
        };
        let columns = self.columns;
        let across = range(low.x, high.x, columns);
        range(low.y, high.y, self.rows)
            .flat_map(move |row| across.clone().map(move |column| row * columns + column))
    }

    /// Add edge `e` to every cell the segment from `a` to `b` crosses.
    fn add_edge(&mut self, e: u32, a: Vec2, b: Vec2) {
        // Rounding must not leave out a cell the segment only touches.
        const SLACK: f32 = 0.5;
        let (a, b) = if a.x <= b.x { (a, b) } else { (b, a) };
        let columns = self.cells(
            Vec2::new(a.x - SLACK, self.origin.y),
            Vec2::new(b.x + SLACK, self.origin.y),
        );
        let slope = (b.y - a.y) / (b.x - a.x).max(1e-6);
        for column in columns {
            let left = self.origin.x + column as f32 * Self::CELL;
            // Where the segment enters and leaves this column.
            let at = |x: f32| {
                if x <= a.x {
                    a.y
                } else if x >= b.x {
                    b.y
                } else {
                    a.y + (x - a.x) * slope
                }
            };
            let (from, to) = (at(left - SLACK), at(left + Self::CELL + SLACK));
            let middle = left + Self::CELL * 0.5;
            let cells = self.cells(
                Vec2::new(middle, from.min(to) - SLACK),
                Vec2::new(middle, from.max(to) + SLACK),
            );
            for cell in cells {
                self.edges[cell].push(e);
            }
        }
    }

    /// Elements from `cells` near `pointer`, by distance on screen and then
    /// by index; each only once.
    fn near(
        &self,
        cells: &[Vec<u32>],
        pointer: Vec2,
        distance: impl Fn(u32) -> Option<f32>,
    ) -> Vec<(f32, u32)> {
        let reach = Vec2::splat(PICK_PIXELS);
        let mut near: Vec<(f32, u32)> = self
            .cells(pointer - reach, pointer + reach)
            .flat_map(|cell| &cells[cell])
            .filter_map(|&i| Some((distance(i).filter(|d| *d <= PICK_PIXELS)?, i)))
            .collect();
        near.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        near.dedup();
        near
    }
}

impl Studio {
    /// Whether Edit mode draws the cage wire itself (the selected object has
    /// active modifiers, so the GPU wireframe of the surface would show the
    /// evaluated topology instead of the editable one).
    pub(crate) fn cage_overlay_active(&self) -> bool {
        self.mesh_editing()
            && self
                .selected
                .is_some_and(|id| has_viewport_modifiers(&self.scene, id))
    }

    /// Whether nothing hides `point` from the camera. The first call after an
    /// edit builds the scene's ray query.
    fn in_view(&self, point: Vec3) -> bool {
        visible_in_query(self.scene.camera, self.visibility_query(), point)
    }

    fn view_key(&self, object: u64) -> ViewKey {
        ViewKey {
            revision: self.scene_revision,
            camera: self.scene.camera,
            bounds: self.bounds.get(),
            object,
        }
    }

    /// The cached cage (wire and dots) for the viewport overlay.
    pub(crate) fn cage_wire(&self) -> Option<Rc<CageWire>> {
        if !self.mesh_editing() {
            return None;
        }
        let object = self.selected?;
        let cage = self.selected_cage()?;
        let key = CageKey {
            view: self.view_key(object),
            mode: self.edit_mode,
            // A transform moves vertices without changing the elements.
            dragging: self
                .transform_drag
                .as_ref()
                .is_some_and(|drag| drag.mesh_tool.is_none()),
        };
        let size = [cage.mesh.positions.len(), cage.mesh.faces.len()];
        let mut cache = self.model.cage.cage.borrow_mut();
        let mut visible = None;
        if let Some(cached) = cache.as_ref() {
            if cached.key == key {
                return Some(cached.wire.clone());
            }
            let same_view = ViewKey {
                revision: key.view.revision,
                ..cached.key.view
            } == key.view;
            if key.dragging && same_view && cached.key.mode == key.mode && cached.size == size {
                // What was in view stays drawn as it moves. Testing it again
                // would rebuild the scene's ray query and trace every vertex
                // for each pointer move; the end of the drag does it once.
                visible = Some(cached.visible.clone());
            }
        }
        let visible = match visible {
            Some(visible) => visible,
            None => Rc::new(visible_cage(
                self.scene.camera,
                &|point| self.in_view(point),
                &cage,
                &*self.cage_topology()?,
                self.edit_mode,
                self.cage_overlay_active(),
                key.view.bounds,
            )),
        };
        let wire = Rc::new(visible.place(&cage));
        *cache = Some(CachedCage {
            key,
            size,
            visible,
            wire: wire.clone(),
        });
        Some(wire)
    }

    /// Adjacency of the selected object's cage, kept until the scene changes.
    pub(crate) fn cage_topology(&self) -> Option<Rc<MeshTopology>> {
        let id = self.selected?;
        let mut cache = self.model.cage.topology.borrow_mut();
        if let Some((revision, object, topology)) = cache.as_ref()
            && (*revision, *object) == (self.scene_revision, id)
        {
            return Some(topology.clone());
        }
        let topology = Rc::new(MeshTopology::new(self.selected_cage()?.mesh));
        *cache = Some((self.scene_revision, id, topology.clone()));
        Some(topology)
    }

    fn cage_on_screen(&self) -> Option<Rc<ScreenIndex>> {
        let key = self.view_key(self.selected?);
        let mut cache = self.model.cage.screen.borrow_mut();
        if let Some((cached, index)) = cache.as_ref()
            && *cached == key
        {
            return Some(index.clone());
        }
        let index = Rc::new(ScreenIndex::new(
            &self.selected_cage()?,
            &*self.cage_topology()?,
            &key,
        ));
        *cache = Some((key, index.clone()));
        Some(index)
    }

    /// `lines` split into the pieces the camera sees and those behind a
    /// surface, from `cache` while the view stays the same.
    pub(crate) fn clip_lines(
        &self,
        lines: &[[Vec3; 2]],
        cache: &ClippedLines,
    ) -> Rc<[Vec<[Vec3; 2]>; 2]> {
        let key = self.view_key(self.selected.unwrap_or_default());
        let mut cache = cache.borrow_mut();
        if let Some((cached, clipped)) = cache.as_ref()
            && *cached == key
        {
            return clipped.clone();
        }
        let mut clipped = [Vec::new(), Vec::new()];
        for &[a, b] in lines {
            clip_line(
                |point| self.in_view(point),
                a,
                b,
                |stretch, seen| {
                    clipped[usize::from(!seen)].push(stretch.map(|t| a.lerp(b, t)));
                },
            );
        }
        let clipped = Rc::new(clipped);
        *cache = Some((key, clipped.clone()));
        clipped
    }

    /// The cage edge of the selected object nearest `pointer` (within
    /// `PICK_PIXELS`), and where along it (0 at the edge's first vertex).
    pub(crate) fn pick_cage_edge(&self, pointer: Vec2) -> Option<([u32; 2], f32)> {
        let cage = self.selected_cage()?;
        let topology = self.cage_topology()?;
        let screen = self.cage_on_screen()?;
        let matrix = self.view_projection();
        let along = |[a, b]: [u32; 2]| {
            let (pa, pb) = (screen.points[a as usize]?, screen.points[b as usize]?);
            let t = (pointer - pa).dot(pb - pa) / (pb - pa).length_squared().max(1e-10);
            let t = t.clamp(0., 1.);
            Some((t, pointer.distance(pa.lerp(pb, t))))
        };
        let near = screen.near(&screen.edges, pointer, |e| {
            along(topology.edge(e as usize)).map(|(_, distance)| distance)
        });
        near.into_iter().find_map(|(_, e)| {
            let edge = topology.edge(e as usize);
            let (t, _) = along(edge)?;
            let [a, b] = edge.map(|i| {
                cage.world_transform
                    .transform_point3(cage.mesh.positions[i as usize])
            });
            // Perspective-correct parameter along the world edge.
            let wa = (matrix * a.extend(1.)).w;
            let wb = (matrix * b.extend(1.)).w;
            let world_t = t * wa / ((1. - t) * wb + t * wa).max(1e-9);
            self.in_view(a.lerp(b, world_t)).then_some((edge, world_t))
        })
    }

    /// The cage vertex of the selected object nearest `pointer`.
    pub(crate) fn pick_cage_vertex(&self, pointer: Vec2) -> Option<u32> {
        let cage = self.selected_cage()?;
        let screen = self.cage_on_screen()?;
        let near = screen.near(&screen.vertices, pointer, |i| {
            Some(screen.points[i as usize]?.distance(pointer))
        });
        near.into_iter().map(|(_, i)| i).find(|&i| {
            let world = cage
                .world_transform
                .transform_point3(cage.mesh.positions[i as usize]);
            self.in_view(world)
        })
    }

    /// The cage face of the selected object under `pointer`, and the world
    /// hit point.
    pub(crate) fn pick_cage_face(&self, pointer: Vec2) -> Option<(usize, Vec3)> {
        let id = self.selected?;
        let ray = self.pointer_ray(pointer)?;
        let index = {
            let mut cache = self.model.cage.surface.borrow_mut();
            match cache.as_ref() {
                Some((revision, index)) if *revision == self.scene_revision => index.clone(),
                _ => {
                    let index = Rc::new(PickIndex::cages(&self.scene));
                    *cache = Some((self.scene_revision, index.clone()));
                    index
                }
            }
        };
        let hit = index.pick(ray).filter(|hit| hit.object == id)?;
        Some((hit.face, hit.position))
    }

    /// The element of the current select mode under `pointer`.
    pub(crate) fn pick_cage_element(&self, pointer: Vec2) -> Option<MeshElement> {
        match self.edit_mode {
            EditMode::Vertex => self.pick_cage_vertex(pointer).map(MeshElement::Vertex),
            EditMode::Edge => self
                .pick_cage_edge(pointer)
                .map(|(edge, _)| MeshElement::Edge(sorted(edge))),
            EditMode::Face => self
                .pick_cage_face(pointer)
                .map(|(face, _)| MeshElement::Face(face)),
            EditMode::Object => None,
        }
    }
}

pub(crate) fn sorted([a, b]: [u32; 2]) -> [u32; 2] {
    [a.min(b), a.max(b)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use supersolid_core::modifiers::SubdivisionModifier;
    use supersolid_core::{Modifier, ModifierKind, Primitive};

    fn view(scene: &Scene, id: u64, mode: EditMode, wire: bool) -> CageWire {
        let cage = scene.cage_instance(id).unwrap();
        let bounds = Bounds::new(
            gpui::point(gpui::px(0.), gpui::px(0.)),
            gpui::size(gpui::px(1000.), gpui::px(800.)),
        );
        let query = supersolid_core::SurfaceQuery::new(scene);
        visible_cage(
            scene.camera,
            &|point| visible_in_query(scene.camera, &query, point),
            &cage,
            &MeshTopology::new(cage.mesh),
            mode,
            wire,
            bounds,
        )
        .place(&cage)
    }

    #[test]
    fn cage_draws_only_for_active_viewport_modifiers() {
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Cube);
        assert!(!has_viewport_modifiers(&scene, id));
        let mut subdivision = Modifier::new(ModifierKind::Subdivision(SubdivisionModifier {
            levels: 2,
            ..Default::default()
        }));
        scene.add_modifier(id, subdivision.clone()).unwrap();
        assert!(has_viewport_modifiers(&scene, id));
        subdivision.show_in_viewport = false;
        scene.set_modifier(id, 0, subdivision).unwrap();
        assert!(!has_viewport_modifiers(&scene, id));
    }

    #[test]
    fn cage_wire_follows_the_base_mesh_not_the_evaluated_one() {
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Cube);
        scene
            .add_modifier(
                id,
                Modifier::new(ModifierKind::Subdivision(SubdivisionModifier {
                    levels: 2,
                    ..Default::default()
                })),
            )
            .unwrap();
        let evaluated = scene.mesh_instance(id).unwrap().mesh.edges().len();
        let wire = view(&scene, id, EditMode::Vertex, true);
        let pieces = wire.runs.len() + wire.hidden.len();
        // Twelve cube edges, each split at most a few times by occlusion.
        assert!(
            (12..=12 * EDGE_SAMPLES).contains(&pieces),
            "{pieces} pieces"
        );
        assert!(evaluated > 12 * 4);
        assert!(!wire.vertices.is_empty() && wire.vertices.len() <= 8);
        let faces = view(&scene, id, EditMode::Face, false);
        assert!(faces.runs.is_empty() && faces.vertices.is_empty());
        assert!((1..=6).contains(&faces.faces.len()));
    }

    #[test]
    fn plain_meshes_get_dots_but_no_overlay_wire() {
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Cube);
        let wire = view(&scene, id, EditMode::Edge, false);
        assert!(wire.runs.is_empty() && wire.hidden.is_empty());
        // A cube shows at most seven corners from any outside view.
        assert!(
            (4..=7).contains(&wire.vertices.len()),
            "{}",
            wire.vertices.len()
        );
    }

    #[test]
    fn dots_and_wire_too_dense_to_draw_are_left_out() {
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Sphere);
        scene.camera.distance = 4.;
        assert!(!view(&scene, id, EditMode::Edge, false).vertices.is_empty());
        assert!(!view(&scene, id, EditMode::Face, false).faces.is_empty());
        // The same sphere, about 60 pixels wide.
        scene.camera.distance *= 8.;
        assert!(view(&scene, id, EditMode::Edge, false).vertices.is_empty());
        assert!(view(&scene, id, EditMode::Face, false).faces.is_empty());
        // Vertex mode picks vertices, so it keeps them.
        assert!(
            !view(&scene, id, EditMode::Vertex, false)
                .vertices
                .is_empty()
        );
        scene.camera.distance *= 8.;
        assert!(view(&scene, id, EditMode::Vertex, true).runs.is_empty());
    }

    /// A sphere of radius 1 with `rings` circles of `around` vertices and two
    /// poles.
    fn dense_sphere(rings: u32, around: u32) -> supersolid_core::Mesh {
        use std::f32::consts::{PI, TAU};
        let mut positions = vec![Vec3::Y];
        for ring in 1..=rings {
            let (sin, cos) = (ring as f32 / (rings + 1) as f32 * PI).sin_cos();
            positions.extend((0..around).map(|i| {
                let turn = i as f32 / around as f32 * TAU;
                Vec3::new(sin * turn.sin(), cos, sin * turn.cos())
            }));
        }
        positions.push(Vec3::NEG_Y);
        let last = positions.len() as u32 - 1;
        let at = |ring: u32, i: u32| 1 + ring * around + i % around;
        let faces = (0..around)
            .flat_map(|i| {
                let mut column = vec![
                    vec![0, at(0, i), at(0, i + 1)],
                    vec![last, at(rings - 1, i + 1), at(rings - 1, i)],
                ];
                column.extend((0..rings - 1).map(|ring| {
                    vec![
                        at(ring, i),
                        at(ring + 1, i),
                        at(ring + 1, i + 1),
                        at(ring, i + 1),
                    ]
                }));
                column
            })
            .collect();
        supersolid_core::Mesh::new(positions, faces)
    }

    #[test]
    fn dots_stay_where_a_close_view_spreads_them_out() {
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Cube);
        *scene.object_mesh_mut(id).unwrap() = dense_sphere(62, 122);
        scene.camera.target = Vec3::ZERO;
        let bounds = Bounds::new(
            gpui::point(gpui::px(0.), gpui::px(0.)),
            gpui::size(gpui::px(1000.), gpui::px(800.)),
        );
        // What the painter measures once it has the dots.
        let drawn = |scene: &Scene, points: Vec<Vec3>| {
            let camera = scene.camera;
            let matrix = camera.projection_matrix(1.25) * camera.view_matrix();
            screen_spacing(
                points
                    .into_iter()
                    .filter_map(|p| project(p, matrix, bounds)),
            )
        };
        let vertices = |scene: &Scene, mode| -> Vec<Vec3> {
            let wire = view(scene, id, mode, false);
            wire.vertices.iter().map(|(_, p)| *p).collect()
        };
        // Only a quarter to a fifth of a sphere this close is in view.
        for (distance, orthographic) in [(2.5, false), (2., false), (1.3, false), (2., true)] {
            scene.camera.distance = distance;
            scene.camera.orthographic = orthographic;
            let every = vertices(&scene, EditMode::Vertex);
            assert!(drawn(&scene, every.clone()) >= EDGE_DOT_SPACING);
            assert_eq!(vertices(&scene, EditMode::Edge), every, "{distance}");
            let faces = view(&scene, id, EditMode::Face, false).faces;
            let spacing = drawn(&scene, faces.iter().map(|(_, p)| *p).collect());
            if distance < 2.5 && !orthographic {
                assert!(!faces.is_empty(), "no face dots at {distance}");
                assert!(spacing >= FACE_DOT_SPACING, "{spacing} at {distance}");
            }
        }
        // Farther out they are too close together, and cost no rays.
        scene.camera.orthographic = false;
        scene.camera.distance = 6.;
        let every = vertices(&scene, EditMode::Vertex);
        assert!(drawn(&scene, every) < EDGE_DOT_SPACING);
        assert!(vertices(&scene, EditMode::Edge).is_empty());
    }

    #[test]
    fn marked_edges_are_clipped_with_the_cage() {
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Cube);
        let mesh = scene.object_mesh_mut(id).unwrap();
        let edges = mesh.edges();
        mesh.set_seams(edges.iter().copied(), true).unwrap();
        mesh.set_sharp_edges(edges.iter().copied(), true).unwrap();
        let wire = view(&scene, id, EditMode::Object, false);
        // Nine of a cube's edges face any corner view.
        assert_eq!((wire.seams.len(), wire.sharp.len()), (9, 9));
    }

    #[test]
    fn a_segment_is_in_every_cell_it_crosses() {
        let mut index = ScreenIndex {
            columns: 20,
            rows: 16,
            origin: Vec2::new(30., 10.),
            points: Vec::new(),
            edges: vec![Vec::new(); 320],
            vertices: Vec::new(),
        };
        let ends = [
            (Vec2::new(40., 20.), Vec2::new(400., 300.)),
            (Vec2::new(400., 20.), Vec2::new(-900., 390.)),
            (Vec2::new(100., -5000.), Vec2::new(100., 5000.)),
            (Vec2::new(-1.0e9, 200.), Vec2::new(1.0e9, 201.)),
            (Vec2::new(78., 58.), Vec2::new(78., 58.)),
            (Vec2::new(-50., -60.), Vec2::new(-10., -10.)),
        ];
        for (e, (a, b)) in ends.into_iter().enumerate() {
            index.add_edge(e as u32, a, b);
            for i in 0..=10_000 {
                let p = a
                    .as_dvec2()
                    .lerp(b.as_dvec2(), i as f64 / 10_000.)
                    .as_vec2();
                for cell in index.cells(p, p) {
                    assert!(index.edges[cell].contains(&(e as u32)), "{e} misses {p}");
                }
            }
        }
        // Lines do not fill their bounding box, and stay out when off screen.
        let filled = |e: u32| index.edges.iter().filter(|c| c.contains(&e)).count();
        assert!(filled(0) < 40, "{}", filled(0));
        assert_eq!((filled(2), filled(3), filled(5)), (16, 20, 0));
    }
}
