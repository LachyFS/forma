//! What the UV canvas draws, kept between repaints.
//!
//! The window repaints for every orbit step and hover, and a dense mesh has
//! more UV corners than a frame can measure, sort and stroke. So the canvas
//! keeps three things, each until what it depends on changes: the
//! [`UvLayout`] (the mesh's UVs), the [`UvMarks`] (the selection) and the
//! [`UvPaths`] (both, and the canvas's zoom and pan).
use super::uv_editor::{area2, face_area, point_in_polygon, to_screen};
use crate::app::{EditMode, Studio};
use crate::sketch::overlay::{fill_path, stroke_paths};
use glam::Vec2;
use gpui::{Bounds, Path, Pixels, Point, point, px};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;
use supersolid_core::{Mesh, MeshElement};

/// UV points merge within a 4096th of the tile.
const POINT_GRID: f32 = 4096.;
/// The canvas's outline width.
const EDGE_WIDTH: f32 = 1.25;

/// One face of the layout; its corners are a run of [`UvLayout::corners`].
pub(crate) struct UvFace {
    pub face: usize,
    pub island: usize,
    start: u32,
    end: u32,
}

/// The shown faces' UVs and the measurements the pane states.
#[derive(Default)]
pub(crate) struct UvLayout {
    /// Different for every layout built.
    serial: u64,
    /// The serial of the layout whose faces, islands and seams this shares:
    /// its own, except while a drag moves UVs.
    base: u64,
    /// Ascending by face.
    pub faces: Vec<UvFace>,
    /// UVs of every face, one face after the other.
    pub corners: Vec<Vec2>,
    /// The mesh vertex of each corner.
    pub vertices: Vec<u32>,
    /// One corner for each UV vertex: corners merged where faces share a
    /// vertex and its UV.
    pub points: Vec<u32>,
    /// Edges marked as seams, as corners.
    pub seams: Vec<[u32; 2]>,
    pub islands: usize,
    pub coverage: f32,
    pub stretch: f32,
    pub density: f32,
    pub has_uvs: bool,
    grid: OnceCell<UvGrid>,
}

impl UvLayout {
    /// The UV layout of the faces `shown` (every face when empty) of `mesh`.
    /// `moved` is the layout of the same faces before a drag moved some of
    /// them: which faces join is then left until the drag ends.
    pub(crate) fn new(mesh: &Mesh, shown: &BTreeSet<usize>, moved: Option<&Self>) -> Self {
        let Some(map) = mesh.active_uv_map() else {
            return Self::default();
        };
        let mut layout = Self {
            has_uvs: true,
            ..Default::default()
        };
        let (mut uv_total, mut world_total) = (0f32, 0f32);
        let mut ratios = Vec::with_capacity(mesh.faces.len());
        for (face, vertices) in mesh.faces.iter().enumerate() {
            if !shown.is_empty() && !shown.contains(&face) {
                continue;
            }
            let Some(uvs) = map.uvs.get(face).filter(|uvs| uvs.len() == vertices.len()) else {
                continue;
            };
            let start = layout.corners.len() as u32;
            layout.corners.extend_from_slice(uvs);
            layout.vertices.extend_from_slice(vertices);
            layout.faces.push(UvFace {
                face,
                island: 0,
                start,
                end: layout.corners.len() as u32,
            });
            let uv_area = area2(uvs).abs() * 0.5;
            let world_area = face_area(mesh, vertices);
            uv_total += uv_area;
            world_total += world_area;
            if world_area > 1.0e-12 {
                ratios.push((uv_area / world_area, world_area));
            }
        }
        layout.coverage = uv_total;
        if world_total > 1.0e-12 && uv_total > 1.0e-12 {
            let mean = uv_total / world_total;
            layout.stretch = ratios
                .iter()
                .map(|(ratio, area)| (ratio / mean).max(1.0e-6).ln().abs() * area)
                .sum::<f32>()
                / world_total;
            layout.density = mean.sqrt() * 1024.;
        }
        if let Some(moved) = moved.filter(|moved| moved.faces.len() == layout.faces.len()) {
            layout.base = moved.base;
            layout.islands = moved.islands;
            layout.seams.clone_from(&moved.seams);
            for (face, old) in layout.faces.iter_mut().zip(&moved.faces) {
                face.island = old.island;
            }
        } else {
            layout.join(mesh, shown);
        }
        layout.points = layout.merged_points(mesh.positions.len());
        layout
    }

    /// Find the islands and the seams.
    fn join(&mut self, mesh: &Mesh, shown: &BTreeSet<usize>) {
        let islands = mesh.uv_islands(shown, mesh.attributes.active_uv_map);
        let mut island_of = vec![0; mesh.faces.len()];
        for (index, island) in islands.iter().enumerate() {
            for &face in island {
                if let Some(slot) = island_of.get_mut(face) {
                    *slot = index;
                }
            }
        }
        self.islands = islands.len();
        for face in &mut self.faces {
            face.island = island_of[face.face];
        }
        if !mesh.attributes.seams.is_empty() {
            self.seams = self
                .edges()
                .filter(|[a, b]| {
                    mesh.is_seam(self.vertices[*a as usize], self.vertices[*b as usize])
                })
                .collect();
        }
    }

    /// The first corner of each UV vertex. Sorting the corners of one mesh
    /// vertex at a time keeps this linear in the size of the mesh.
    fn merged_points(&self, vertex_count: usize) -> Vec<u32> {
        let mut next = vec![0u32; vertex_count + 1];
        for &vertex in &self.vertices {
            next[vertex as usize + 1] += 1;
        }
        for i in 0..vertex_count {
            next[i + 1] += next[i];
        }
        let offsets = next.clone();
        let mut order = vec![0u32; self.vertices.len()];
        for (corner, &vertex) in self.vertices.iter().enumerate() {
            order[next[vertex as usize] as usize] = corner as u32;
            next[vertex as usize] += 1;
        }
        let place = |corner: u32| {
            let uv = self.corners[corner as usize] * POINT_GRID;
            (uv.x.round() as i32, uv.y.round() as i32)
        };
        let mut points = Vec::with_capacity(vertex_count);
        for range in offsets.windows(2) {
            let corners = &mut order[range[0] as usize..range[1] as usize];
            corners.sort_unstable_by_key(|&corner| (place(corner), corner));
            let distinct = corners.chunk_by(|&a, &b| place(a) == place(b));
            points.extend(distinct.map(|same| same[0]));
        }
        points
    }

    /// Every edge of every face, as its two corners.
    fn edges(&self) -> impl Iterator<Item = [u32; 2]> + '_ {
        self.faces.iter().flat_map(|face| {
            let (start, end) = (face.start, face.end);
            (start..end).map(move |k| [k, if k + 1 == end { start } else { k + 1 }])
        })
    }

    pub(crate) fn uvs(&self, face: &UvFace) -> &[Vec2] {
        &self.corners[face.start as usize..face.end as usize]
    }

    /// The UVs of mesh face `face`, when it is shown.
    pub(crate) fn face_uvs(&self, face: usize) -> Option<&[Vec2]> {
        let index = self.faces.binary_search_by_key(&face, |f| f.face).ok()?;
        Some(self.uvs(&self.faces[index]))
    }

    /// The topmost face at `uv`: the one painted last.
    pub(crate) fn face_at(&self, uv: Vec2) -> Option<usize> {
        self.grid
            .get_or_init(|| UvGrid::new(self))
            .faces_near(uv)
            .iter()
            .rev()
            .map(|&index| &self.faces[index as usize])
            .find(|face| point_in_polygon(uv, self.uvs(face)))
            .map(|face| face.face)
    }
}

/// The faces of a layout by the cells of a grid over it.
struct UvGrid {
    min: Vec2,
    cell: Vec2,
    size: [usize; 2],
    offsets: Vec<u32>,
    /// Indices into [`UvLayout::faces`], ascending in each cell.
    faces: Vec<u32>,
}

impl UvGrid {
    fn new(layout: &UvLayout) -> Self {
        let bounds: Vec<(Vec2, Vec2)> = layout
            .faces
            .iter()
            .map(|face| {
                let start = (Vec2::MAX, Vec2::MIN);
                let uvs = layout.uvs(face).iter();
                uvs.fold(start, |(low, high), &uv| (low.min(uv), high.max(uv)))
            })
            .collect();
        let (mut min, mut max, mut mean) = (Vec2::MAX, Vec2::MIN, Vec2::ZERO);
        for (low, high) in &bounds {
            min = min.min(*low);
            max = max.max(*high);
            mean += (*high - *low) / bounds.len() as f32;
        }
        // Cells about as large as a face, and no more of them than faces, so
        // neither tiny nor overlapping faces fill the lists.
        let side = (bounds.len() as f32).sqrt().max(1.);
        let extent = (max - min).max(Vec2::splat(1.0e-6));
        let cell = (extent / side).max(mean);
        let count = |extent: f32, cell: f32| ((extent / cell).ceil() as usize).max(1);
        let mut grid = Self {
            min,
            cell,
            size: [count(extent.x, cell.x), count(extent.y, cell.y)],
            offsets: Vec::new(),
            faces: Vec::new(),
        };
        if bounds.is_empty() || !(extent.is_finite() && cell.is_finite()) {
            grid.size = [0, 0];
            return grid;
        }
        let mut offsets = vec![0u32; grid.size[0] * grid.size[1] + 1];
        for (low, high) in &bounds {
            grid.cells(*low, *high, |cell| offsets[cell + 1] += 1);
        }
        for i in 1..offsets.len() {
            offsets[i] += offsets[i - 1];
        }
        let mut next = offsets.clone();
        let mut faces = vec![0; offsets[offsets.len() - 1] as usize];
        for (index, (low, high)) in bounds.iter().enumerate() {
            grid.cells(*low, *high, |cell| {
                faces[next[cell] as usize] = index as u32;
                next[cell] += 1;
            });
        }
        grid.offsets = offsets;
        grid.faces = faces;
        grid
    }

    /// The cell column and row of `uv`, clamped to the grid.
    fn cell_of(&self, uv: Vec2) -> [usize; 2] {
        let at = ((uv - self.min) / self.cell).max(Vec2::ZERO);
        [
            (at.x as usize).min(self.size[0] - 1),
            (at.y as usize).min(self.size[1] - 1),
        ]
    }

    fn cells(&self, low: Vec2, high: Vec2, mut visit: impl FnMut(usize)) {
        let ([left, bottom], [right, top]) = (self.cell_of(low), self.cell_of(high));
        for row in bottom..=top {
            for column in left..=right {
                visit(row * self.size[0] + column);
            }
        }
    }

    fn faces_near(&self, uv: Vec2) -> &[u32] {
        if self.faces.is_empty() || !uv.is_finite() {
            return &[];
        }
        let [column, row] = self.cell_of(uv);
        let cell = row * self.size[0] + column;
        &self.faces[self.offsets[cell] as usize..self.offsets[cell + 1] as usize]
    }
}

/// The selection on a layout.
#[derive(Default)]
pub(crate) struct UvMarks {
    /// Whether each of [`UvLayout::faces`] is selected.
    pub faces: Vec<bool>,
    /// Whether each mesh vertex is selected.
    pub vertices: Vec<bool>,
    /// Edges whose two vertices are selected, as corners.
    pub edges: Vec<[u32; 2]>,
}

impl UvMarks {
    pub(crate) fn new(
        layout: &UvLayout,
        faces: &BTreeSet<usize>,
        vertices: impl IntoIterator<Item = u32>,
    ) -> Self {
        let count = layout.vertices.iter().max().map_or(0, |v| *v as usize + 1);
        let mut on = vec![false; count];
        for vertex in vertices {
            if let Some(slot) = on.get_mut(vertex as usize) {
                *slot = true;
            }
        }
        let both = |[a, b]: &[u32; 2]| {
            on[layout.vertices[*a as usize] as usize] && on[layout.vertices[*b as usize] as usize]
        };
        Self {
            faces: layout
                .faces
                .iter()
                .map(|f| faces.contains(&f.face))
                .collect(),
            edges: layout.edges().filter(both).collect(),
            vertices: on,
        }
    }
}

/// Where the canvas shows the layout.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct UvView {
    pub bounds: Bounds<Pixels>,
    /// Screen position of UV 0, 0.
    pub origin: Vec2,
    /// Pixels per UV unit.
    pub scale: f32,
}

/// The canvas's paths for one view. A drag moves only the selected faces, so
/// the others have paths of their own that outlast it.
#[derive(Default)]
pub(crate) struct UvPaths {
    still: Option<((u64, u64, UvView), StillPaths)>,
    moving: Option<((u64, u64, UvView), MovingPaths)>,
}

/// Paths of the faces that are not selected.
#[derive(Default)]
pub(crate) struct StillPaths {
    /// One fill for each island tint in use, with the tint's index.
    pub fills: Vec<(usize, Path)>,
    pub edges: Vec<Path>,
}

/// Paths of the selected faces, and of the marked edges anywhere.
#[derive(Default)]
pub(crate) struct MovingPaths {
    pub fill: Option<Path>,
    pub edges: Vec<Path>,
    pub selected_edges: Vec<Path>,
    pub seams: Vec<Path>,
}

impl UvPaths {
    /// The paths of `drawing` in `view`, with `tints` island colours.
    pub(crate) fn get(
        &mut self,
        drawing: &UvDrawing,
        view: UvView,
        tints: usize,
    ) -> (&StillPaths, &MovingPaths) {
        let UvDrawing {
            layout,
            marks,
            selection,
        } = drawing;
        let outlines = |selected: bool| {
            layout
                .faces
                .iter()
                .zip(&marks.faces)
                .filter(move |(_, on)| **on == selected)
                .filter_map(|(face, _)| Some((face.island, outline(layout.uvs(face), view)?)))
        };
        let key = (layout.base, *selection, view);
        if self.still.as_ref().is_none_or(|(kept, _)| *kept != key) {
            let mut islands: Vec<Vec<Vec<Point<Pixels>>>> = vec![Vec::new(); tints];
            for (island, outline) in outlines(false) {
                islands[island % tints].push(outline);
            }
            let fills = islands.iter().enumerate();
            let still = StillPaths {
                fills: fills
                    .filter_map(|(tint, polygons)| Some((tint, fill_path(polygons)?)))
                    .collect(),
                edges: stroke_paths(&islands.concat(), EDGE_WIDTH),
            };
            self.still = Some((key, still));
        }
        let key = (layout.serial, *selection, view);
        if self.moving.as_ref().is_none_or(|(kept, _)| *kept != key) {
            let faces: Vec<_> = outlines(true).map(|(_, outline)| outline).collect();
            let lines = |edges: &[[u32; 2]]| -> Vec<_> {
                edges
                    .iter()
                    .filter_map(|edge| outline(&edge.map(|c| layout.corners[c as usize]), view))
                    .collect()
            };
            let moving = MovingPaths {
                fill: fill_path(&faces),
                edges: stroke_paths(&faces, EDGE_WIDTH),
                selected_edges: stroke_paths(&lines(&marks.edges), 2.),
                seams: stroke_paths(&lines(&layout.seams), 2.),
            };
            self.moving = Some((key, moving));
        }
        let (Some((_, still)), Some((_, moving))) = (&self.still, &self.moving) else {
            unreachable!("both were just built")
        };
        (still, moving)
    }
}

/// `uvs` on screen as a closed run, or `None` when it lies outside the
/// canvas.
fn outline(uvs: &[Vec2], view: UvView) -> Option<Vec<Point<Pixels>>> {
    let mut run = Vec::with_capacity(uvs.len() + 1);
    run.extend(uvs.iter().map(|uv| to_screen(*uv, view.origin, view.scale)));
    let first = *run.first()?;
    let (low, high) = run
        .iter()
        .fold((first, first), |(low, high), p| (low.min(p), high.max(p)));
    // Half the widest line reaches past its points.
    let reach = point(px(1.), px(1.));
    let near = view.bounds.origin - reach;
    let far = view.bounds.bottom_right() + reach;
    if high.x < near.x || high.y < near.y || low.x > far.x || low.y > far.y {
        return None;
    }
    if uvs.len() > 2 {
        run.push(first);
    }
    Some(run)
}

/// Everything the canvas draws for the mesh.
#[derive(Clone)]
pub(crate) struct UvDrawing {
    pub layout: Rc<UvLayout>,
    pub marks: Rc<UvMarks>,
    /// Names the selection `marks` shows.
    selection: u64,
}

/// What a layout was built from.
#[derive(Clone, PartialEq)]
struct LayoutKey {
    revision: u64,
    object: u64,
    map: usize,
    /// The selection, when only selected faces show.
    selection: Option<u64>,
}

/// The selection last seen, numbered.
#[derive(Default)]
struct Selection {
    serial: u64,
    mode: Option<EditMode>,
    active: Option<MeshElement>,
    elements: BTreeSet<MeshElement>,
}

/// The last value built and what it was built from.
type Kept<K, V> = RefCell<Option<(K, Rc<V>)>>;

/// The canvas's caches, in [`super::uv_editor::UvState`].
#[derive(Default)]
pub(crate) struct UvCache {
    serial: Cell<u64>,
    selection: RefCell<Selection>,
    layout: Kept<LayoutKey, UvLayout>,
    /// By layout base and selection.
    marks: Kept<(u64, u64), UvMarks>,
    pub paths: Rc<RefCell<UvPaths>>,
}

impl Studio {
    /// The number of the current component selection.
    fn uv_selection(&self) -> u64 {
        let mut last = self.model.uv.cache.selection.borrow_mut();
        let active = self.selected_element();
        if last.mode != Some(self.edit_mode)
            || last.active != active
            || last.elements != self.components
        {
            *last = Selection {
                serial: last.serial + 1,
                mode: Some(self.edit_mode),
                active,
                elements: self.components.clone(),
            };
        }
        last.serial
    }

    /// The layout the canvas shows.
    pub(crate) fn uv_layout(&self) -> Option<Rc<UvLayout>> {
        let uv = &self.model.uv;
        let mesh = self.selected_cage()?.mesh;
        let key = LayoutKey {
            revision: self.scene_revision,
            object: self.selected?,
            map: mesh.attributes.active_uv_map,
            selection: (!uv.sync).then(|| self.uv_selection()),
        };
        let mut kept = uv.cache.layout.borrow_mut();
        if let Some((built, layout)) = &*kept
            && *built == key
        {
            return Some(layout.clone());
        }
        // Whatever else changes the scene ends a drag first, so during one
        // only UVs have moved since the last layout.
        let moved = kept.as_ref().filter(|(built, _)| {
            uv.drag.is_some()
                && LayoutKey {
                    revision: key.revision,
                    ..built.clone()
                } == key
        });
        let moved = moved.map(|(_, layout)| layout.as_ref());
        let mut layout = UvLayout::new(mesh, &self.uv_shown_faces(), moved);
        uv.cache.serial.set(uv.cache.serial.get() + 1);
        layout.serial = uv.cache.serial.get();
        if layout.base == 0 {
            layout.base = layout.serial;
        }
        let layout = Rc::new(layout);
        *kept = Some((key, layout.clone()));
        Some(layout)
    }

    /// The layout with the selection on it.
    pub(crate) fn uv_drawing(&self) -> Option<UvDrawing> {
        let layout = self.uv_layout()?;
        let selection = self.uv_selection();
        let key = (layout.base, selection);
        let mut kept = self.model.uv.cache.marks.borrow_mut();
        let marks = match &*kept {
            Some((built, marks)) if *built == key => marks.clone(),
            _ => {
                let marks = Rc::new(UvMarks::new(
                    &layout,
                    &self.selected_faces(),
                    self.component_vertices(),
                ));
                *kept = Some((key, marks.clone()));
                marks
            }
        };
        Some(UvDrawing {
            layout,
            marks,
            selection,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Command;
    use crate::edit_tools::ModelCommand;
    use crate::testing::TestStudio;
    use supersolid_core::{Primitive, Scene};

    fn all() -> BTreeSet<usize> {
        BTreeSet::new()
    }

    /// Meshes with tiny, overlapping, folded and split UV faces.
    fn meshes() -> Vec<Mesh> {
        let mut projected = Mesh::primitive(Primitive::Sphere);
        projected
            .sphere_project(&all(), &Default::default())
            .unwrap();
        let mut boxed = Mesh::primitive(Primitive::Torus);
        boxed.cube_project(&all(), &Default::default()).unwrap();
        let mut packed = Mesh::primitive(Primitive::Cube);
        packed
            .smart_uv_project(&all(), &Default::default())
            .unwrap();
        vec![Mesh::primitive(Primitive::Cube), projected, boxed, packed]
    }

    #[test]
    fn the_face_under_the_pointer_is_the_last_one_painted_there() {
        for mesh in meshes() {
            let uvs = &mesh.active_uv_map().unwrap().uvs;
            let layout = UvLayout::new(&mesh, &all(), None);
            let mut found = 0;
            for step in 0..4000 {
                // Points spread over the layout and a little around it.
                let at = Vec2::new(
                    (step as f32 * 0.618_034).fract(),
                    (step as f32 * 0.754_878).fract(),
                );
                let (low, high) = uvs
                    .iter()
                    .flatten()
                    .fold((Vec2::MAX, Vec2::MIN), |(l, h), p| (l.min(*p), h.max(*p)));
                let uv = low + (at * 1.2 - 0.1) * (high - low);
                let expected = (0..uvs.len())
                    .rev()
                    .find(|face| point_in_polygon(uv, &uvs[*face]));
                assert_eq!(layout.face_at(uv), expected, "{uv}");
                found += usize::from(expected.is_some());
            }
            assert!(found > 1000, "only {found} points on the layout");
            assert_eq!(layout.face_at(Vec2::NAN), None);
        }
        assert_eq!(UvLayout::default().face_at(Vec2::ZERO), None);
    }

    #[test]
    fn corners_merge_where_faces_share_a_vertex_and_its_uv() {
        for mesh in meshes() {
            let uvs = &mesh.active_uv_map().unwrap().uvs;
            let mut expected = std::collections::BTreeMap::new();
            let corners = mesh.faces.iter().flatten().zip(uvs.iter().flatten());
            for (vertex, uv) in corners {
                let place = (*uv * POINT_GRID).round().as_ivec2().to_array();
                expected.entry((*vertex, place)).or_insert(*uv);
            }
            let layout = UvLayout::new(&mesh, &all(), None);
            let points: Vec<Vec2> = layout
                .points
                .iter()
                .map(|corner| layout.corners[*corner as usize])
                .collect();
            assert_eq!(points, expected.into_values().collect::<Vec<_>>());
        }
    }

    /// A Studio with the UV pane open on a cube of separate UV squares.
    fn uv_pane() -> (TestStudio, u64) {
        let mut scene = Scene::empty();
        let id = scene.add(Primitive::Cube);
        let maps = &mut scene.object_mesh_mut(id).unwrap().attributes.uv_maps;
        for (face, uvs) in maps[0].uvs.iter_mut().enumerate() {
            let corner = Vec2::new((face % 3) as f32, (face / 3) as f32) * 0.3;
            let square = [Vec2::ZERO, Vec2::X, Vec2::ONE, Vec2::Y];
            *uvs = square.map(|at| corner + at * 0.25).to_vec();
        }
        let mut studio = TestStudio::open(scene);
        studio.update(|s, w, cx| {
            s.select_objects([id].into(), Some(id));
            s.execute(Command::SetEditMode(EditMode::Face), w, cx);
            s.set_components([MeshElement::Face(0)].into());
            s.execute(Command::Model(ModelCommand::ToggleUvEditor), w, cx);
        });
        (studio, id)
    }

    fn drawing(studio: &mut TestStudio) -> UvDrawing {
        studio.update(|s, _, _| s.uv_drawing().unwrap())
    }

    #[test]
    fn repaints_reuse_what_did_not_change() {
        let (mut studio, id) = uv_pane();
        let first = drawing(&mut studio);
        studio.update(|s, _, cx| {
            s.scene.camera.yaw += 0.1;
            s.invalidate(false, cx);
        });
        let orbited = drawing(&mut studio);
        assert!(Rc::ptr_eq(&first.layout, &orbited.layout));
        assert!(Rc::ptr_eq(&first.marks, &orbited.marks));

        // Another selection marks the same layout.
        studio.update(|s, _, _| s.set_components([MeshElement::Face(3)].into()));
        let selected = drawing(&mut studio);
        assert!(Rc::ptr_eq(&first.layout, &selected.layout));
        assert!(!first.marks.faces[3] && selected.marks.faces[3]);

        // With sync off only the selection shows.
        studio.update(|s, w, cx| {
            s.execute(Command::Model(ModelCommand::ToggleUvSync), w, cx);
        });
        let shown = |drawing: &UvDrawing| -> Vec<usize> {
            drawing.layout.faces.iter().map(|f| f.face).collect()
        };
        assert_eq!(shown(&drawing(&mut studio)), [3]);
        studio.update(|s, _, _| s.set_components([MeshElement::Face(5)].into()));
        assert_eq!(shown(&drawing(&mut studio)), [5]);
        studio.update(|s, w, cx| {
            s.execute(Command::Model(ModelCommand::ToggleUvSync), w, cx);
        });

        // An edit to the mesh lays it out again.
        studio.update(|s, w, cx| {
            s.execute(Command::Model(ModelCommand::MirrorUvs), w, cx);
        });
        let mirrored = drawing(&mut studio);
        assert_ne!(mirrored.layout.corners, first.layout.corners);
        let whole = studio.update(|s, _, _| {
            UvLayout::new(s.scene.object_mesh(id).unwrap(), &all(), None).corners
        });
        assert_eq!(mirrored.layout.corners, whole);
    }

    #[test]
    fn a_drag_moves_the_layout_and_keeps_the_rest() {
        let (mut studio, id) = uv_pane();
        let before = drawing(&mut studio);
        assert_eq!(before.layout.islands, 6);
        let at = studio.update(|s, _, _| {
            let uv = &s.model.uv;
            let (origin, scale) = super::super::uv_editor::frame(uv.bounds.get(), uv.zoom, uv.pan);
            let uvs = before.layout.face_uvs(0).unwrap();
            let center = uvs.iter().sum::<Vec2>() / uvs.len() as f32;
            crate::viewport::mouse_point(to_screen(center, origin, scale))
        });
        let left = Some(gpui::MouseButton::Left);
        studio.press(at, gpui::MouseButton::Left, crate::testing::NONE);
        let mut last = before.clone();
        for step in 1..4 {
            let to = at + Vec2::new(12. * step as f32, 0.);
            studio.drag(to, left, crate::testing::NONE);
            let moved = drawing(&mut studio);
            assert!(!Rc::ptr_eq(&moved.layout, &last.layout), "step {step}");
            assert!(Rc::ptr_eq(&moved.marks, &before.marks), "step {step}");
            assert_eq!(moved.layout.base, before.layout.base);
            assert_ne!(
                moved.layout.face_uvs(0),
                last.layout.face_uvs(0),
                "step {step}"
            );
            assert_eq!(moved.layout.face_uvs(1), before.layout.face_uvs(1));
            // Everything but the islands is measured as if laid out afresh.
            let fresh = studio
                .update(|s, _, _| UvLayout::new(s.scene.object_mesh(id).unwrap(), &all(), None));
            assert_eq!(moved.layout.corners, fresh.corners);
            assert_eq!(moved.layout.points, fresh.points);
            assert_eq!(moved.layout.coverage, fresh.coverage);
            last = moved;
        }
        let to = at + Vec2::new(36., 0.);
        studio.release(to, gpui::MouseButton::Left, crate::testing::NONE);
        let after = drawing(&mut studio);
        assert_ne!(after.layout.base, before.layout.base);
        assert_eq!(after.layout.corners, last.layout.corners);
    }

    #[test]
    fn a_drag_rebuilds_only_the_selected_faces_paths() {
        let (mut studio, _) = uv_pane();
        let first = drawing(&mut studio);
        let view = UvView {
            bounds: Bounds::new(point(px(0.), px(0.)), gpui::size(px(400.), px(400.))),
            origin: Vec2::new(0., 400.),
            scale: 400.,
        };
        let mut paths = UvPaths::default();
        let (still, moving) = paths.get(&first, view, 6);
        assert_eq!(still.fills.len(), 5, "one for each unselected island");
        assert!(!still.edges.is_empty() && moving.fill.is_some());
        let kept = |paths: &UvPaths| {
            let still = paths.still.as_ref().unwrap();
            let moving = paths.moving.as_ref().unwrap();
            (still.0, moving.0)
        };
        let before = kept(&paths);
        // The same layout with its serial bumped, as a drag's next move.
        let layout = studio.update(|s, _, _| {
            let mesh = s.selected_cage().unwrap().mesh;
            let mut layout = UvLayout::new(mesh, &all(), Some(&first.layout));
            layout.serial = first.layout.serial + 1;
            Rc::new(layout)
        });
        paths.get(&UvDrawing { layout, ..first }, view, 6);
        let after = kept(&paths);
        assert!(before.0 == after.0, "the still paths were rebuilt");
        assert!(before.1 != after.1, "the moving paths were not");
        // Zoomed in on an empty corner, nothing is built at all.
        let away = UvView {
            origin: Vec2::new(-9000., 9000.),
            ..view
        };
        let drawing = drawing(&mut studio);
        let (still, moving) = paths.get(&drawing, away, 6);
        assert!(still.fills.is_empty() && still.edges.is_empty());
        assert!(moving.fill.is_none() && moving.edges.is_empty());
    }
}
