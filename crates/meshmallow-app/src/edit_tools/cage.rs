//! The modifier cage in Edit mode: the base mesh's wire drawn over the
//! evaluated surface, and element picking against the base mesh so every
//! index refers to the data the tools change.
use crate::app::{EditMode, Studio};
use crate::viewport::{mouse_point, project, visible_in_query};
use glam::{Mat4, Vec2, Vec3};
use gpui::{Bounds, Pixels};
use meshmallow_core::{EvalMode, MeshElement, Scene};
use std::{cell::RefCell, rc::Rc};

/// Pixels within which the pointer picks an edge or vertex.
pub(crate) const PICK_PIXELS: f32 = 12.;
/// Samples per edge when clipping the cage wire to what the camera sees.
const EDGE_SAMPLES: usize = 6;
/// Above this many edges the wire is drawn unclipped (it would cost too
/// many visibility rays per view change).
const CLIP_LIMIT: usize = 6000;

/// The visible cage wire in world space.
#[derive(Default)]
pub(crate) struct CageWire {
    /// Visible pieces of cage edges.
    pub runs: Vec<Vec<Vec3>>,
    /// Pieces hidden behind the evaluated surface, drawn faintly.
    pub hidden: Vec<Vec<Vec3>>,
    /// Visible vertices (Vertex mode).
    pub vertices: Vec<Vec3>,
}

#[derive(Clone, PartialEq)]
struct CageKey {
    revision: u64,
    camera: meshmallow_core::Camera,
    bounds: Bounds<Pixels>,
    object: u64,
    mode: EditMode,
}

/// Cache of the clipped wire; rebuilt only when the view or scene changes.
#[derive(Default)]
pub(crate) struct CageCache(RefCell<Option<(CageKey, Rc<CageWire>)>>);

/// Whether `object` has a modifier that changes what the viewport shows, so
/// Edit mode must draw the cage separately from the surface.
pub(crate) fn has_viewport_modifiers(scene: &Scene, object: u64) -> bool {
    scene
        .object_modifiers(object)
        .is_some_and(|stack| stack.iter().any(|m| m.is_active(EvalMode::Viewport)))
}

/// Clip `points[0]..points[1]` against occluders by sampling, returning
/// visible and hidden runs.
fn clip_edge(
    scene: &Scene,
    query: &meshmallow_core::SurfaceQuery,
    a: Vec3,
    b: Vec3,
    visible: &mut Vec<Vec<Vec3>>,
    hidden: &mut Vec<Vec<Vec3>>,
) {
    let samples: Vec<(Vec3, bool)> = (0..=EDGE_SAMPLES)
        .map(|i| {
            let p = a.lerp(b, i as f32 / EDGE_SAMPLES as f32);
            (p, visible_in_query(scene.camera, query, p))
        })
        .collect();
    let mut run: Vec<Vec3> = Vec::new();
    let mut state = samples[0].1;
    run.push(samples[0].0);
    for &(p, seen) in &samples[1..] {
        if seen == state {
            run.push(p);
            continue;
        }
        // Split halfway between the samples that disagree.
        let middle = (run[run.len() - 1] + p) * 0.5;
        run.push(middle);
        let finished = std::mem::replace(&mut run, vec![middle, p]);
        if state {
            visible.push(finished);
        } else {
            hidden.push(finished);
        }
        state = seen;
    }
    if run.len() > 1 {
        if state {
            visible.push(run);
        } else {
            hidden.push(run);
        }
    }
}

/// The cage wire of `object`, clipped to what the camera sees.
pub(crate) fn cage_wire(
    scene: &Scene,
    query: &meshmallow_core::SurfaceQuery,
    object: u64,
    mode: EditMode,
) -> CageWire {
    let mut wire = CageWire::default();
    let Some(cage) = scene.cage_instance(object) else {
        return wire;
    };
    let world = |i: u32| {
        cage.world_transform
            .transform_point3(cage.mesh.positions[i as usize])
    };
    let edges = cage.mesh.edges();
    let clip = edges.len() <= CLIP_LIMIT;
    for [a, b] in edges {
        let (pa, pb) = (world(a), world(b));
        if clip {
            clip_edge(scene, query, pa, pb, &mut wire.runs, &mut wire.hidden);
        } else {
            wire.runs.push(vec![pa, pb]);
        }
    }
    if mode == EditMode::Vertex {
        for i in 0..cage.mesh.positions.len() as u32 {
            let p = world(i);
            if !clip || visible_in_query(scene.camera, query, p) {
                wire.vertices.push(p);
            }
        }
    }
    wire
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

    /// The cached cage wire for the viewport overlay.
    pub(crate) fn cage_wire(&self) -> Option<Rc<CageWire>> {
        if !self.cage_overlay_active() {
            return None;
        }
        let object = self.selected?;
        let key = CageKey {
            revision: self.scene_revision,
            camera: self.scene.camera,
            bounds: self.bounds.get(),
            object,
            mode: self.edit_mode,
        };
        if let Some((cached, wire)) = self.model.cage.0.borrow().as_ref()
            && *cached == key
        {
            return Some(wire.clone());
        }
        let wire = Rc::new(cage_wire(
            &self.scene,
            self.visibility_query(),
            object,
            self.edit_mode,
        ));
        *self.model.cage.0.borrow_mut() = Some((key, wire.clone()));
        Some(wire)
    }

    fn view_matrix_and_bounds(&self) -> (Mat4, Bounds<Pixels>) {
        (self.view_projection(), self.bounds.get())
    }

    /// The cage edge of the selected object nearest `pointer` (within
    /// `PICK_PIXELS`), and where along it (0 at the edge's first vertex).
    pub(crate) fn pick_cage_edge(&self, pointer: Vec2) -> Option<([u32; 2], f32)> {
        let cage = self.selected_cage()?;
        let (matrix, bounds) = self.view_matrix_and_bounds();
        let query = self.visibility_query();
        let mut best: Option<([u32; 2], f32, f32)> = None;
        for [i, j] in cage.mesh.edges() {
            let a = cage
                .world_transform
                .transform_point3(cage.mesh.positions[i as usize]);
            let b = cage
                .world_transform
                .transform_point3(cage.mesh.positions[j as usize]);
            let (Some(pa), Some(pb)) = (project(a, matrix, bounds), project(b, matrix, bounds))
            else {
                continue;
            };
            let (pa, pb) = (mouse_point(pa), mouse_point(pb));
            let t =
                ((pointer - pa).dot(pb - pa) / (pb - pa).length_squared().max(1e-10)).clamp(0., 1.);
            let distance = pointer.distance(pa.lerp(pb, t));
            if distance > PICK_PIXELS || best.is_some_and(|(_, _, d)| d <= distance) {
                continue;
            }
            // Perspective-correct parameter along the world edge.
            let wa = (matrix * a.extend(1.)).w;
            let wb = (matrix * b.extend(1.)).w;
            let world_t = t * wa / ((1. - t) * wb + t * wa).max(1e-9);
            if visible_in_query(self.scene.camera, query, a.lerp(b, world_t)) {
                best = Some(([i, j], world_t, distance));
            }
        }
        best.map(|(edge, t, _)| (edge, t))
    }

    /// The cage vertex of the selected object nearest `pointer`.
    pub(crate) fn pick_cage_vertex(&self, pointer: Vec2) -> Option<u32> {
        let cage = self.selected_cage()?;
        let (matrix, bounds) = self.view_matrix_and_bounds();
        let query = self.visibility_query();
        let mut best: Option<(u32, f32)> = None;
        for (i, p) in cage.mesh.positions.iter().enumerate() {
            let world = cage.world_transform.transform_point3(*p);
            let Some(screen) = project(world, matrix, bounds).map(mouse_point) else {
                continue;
            };
            let distance = screen.distance(pointer);
            if distance <= PICK_PIXELS
                && best.is_none_or(|(_, d)| distance < d)
                && visible_in_query(self.scene.camera, query, world)
            {
                best = Some((i as u32, distance));
            }
        }
        best.map(|(i, _)| i)
    }

    /// The cage face of the selected object under `pointer`, and the world
    /// hit point.
    pub(crate) fn pick_cage_face(&self, pointer: Vec2) -> Option<(usize, Vec3)> {
        let id = self.selected?;
        let ray = self.pointer_ray(pointer)?;
        let hit = self
            .scene
            .pick_cage(ray)
            .filter(|hit| hit.object_id == id)?;
        Some((
            hit.face,
            ray.origin + ray.direction.normalize() * hit.distance,
        ))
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
    use meshmallow_core::modifiers::SubdivisionModifier;
    use meshmallow_core::{Modifier, ModifierKind, Primitive};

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
        let query = meshmallow_core::SurfaceQuery::new(&scene);
        let wire = cage_wire(&scene, &query, id, EditMode::Vertex);
        let pieces = wire.runs.len() + wire.hidden.len();
        // Twelve cube edges, each split at most a few times by occlusion.
        assert!(
            (12..=12 * EDGE_SAMPLES).contains(&pieces),
            "{pieces} pieces"
        );
        assert!(evaluated > 12 * 4);
        assert!(!wire.vertices.is_empty() && wire.vertices.len() <= 8);
    }
}
