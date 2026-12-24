//! One-shot mesh operations from the edit menus: merge, delete, dissolve,
//! seams and sharp edges, and UV unwrapping, projection and packing. Each is
//! one undo step and says what it changed.
use super::{Domain, MergeKind, Projection};
use crate::app::{EditMode, Studio};
use gpui::Context;
use std::collections::BTreeSet;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering::Relaxed},
};
use supersolid_core::{
    CubeProjectOptions, DissolveEdgesOptions, DissolveFacesOptions, DissolveVerticesOptions,
    MergeMode, Mesh, MeshElement, MeshSelection, PackOptions, SelectMode, SmartProjectOptions,
    UnwrapMethod, UnwrapOptions, WrapProjectOptions,
};

use crate::ui::format::plural;

/// The elements of `domain` that `elements`, selected in `mode`, cover: a
/// selected edge or face stands for itself and what it is made of, and only
/// selected vertices stand for everything between them.
pub(crate) fn domain_elements(
    mesh: &Mesh,
    elements: &BTreeSet<MeshElement>,
    domain: Domain,
    mode: SelectMode,
) -> BTreeSet<MeshElement> {
    MeshSelection::from_elements(elements)
        .flush(mesh, mode)
        .to_elements(match domain {
            Domain::Vertices => SelectMode::Vertex,
            Domain::Edges => SelectMode::Edge,
            Domain::Faces => SelectMode::Face,
        })
}

/// Merge the selected vertices. Returns the result and how many vertices it
/// removed. `clicked` is the first and the last vertex the user clicked,
/// where the order is known.
pub(crate) fn merge(
    mesh: &Mesh,
    elements: &BTreeSet<MeshElement>,
    kind: MergeKind,
    clicked: [Option<u32>; 2],
) -> anyhow::Result<(Mesh, MeshSelection, usize)> {
    let selection = MeshSelection::from_elements(elements);
    let vertices = selection.touched_vertices(mesh);
    let mut result = mesh.clone();
    let as_vertices = MeshSelection {
        vertices: vertices.clone(),
        ..Default::default()
    }
    .flush(mesh, supersolid_core::SelectMode::Vertex);
    let out = match kind {
        MergeKind::Distance => {
            let (selection, _) = result.merge_by_distance_selected(&as_vertices, 0.001)?;
            selection
        }
        _ => {
            anyhow::ensure!(vertices.len() >= 2, "Select at least two vertices to merge");
            let end = |vertex: Option<u32>| {
                vertex.filter(|v| vertices.contains(v)).ok_or_else(|| {
                    anyhow::anyhow!("Click the vertices one by one to choose which one stays")
                })
            };
            let mode = match kind {
                MergeKind::Center => MergeMode::Center,
                MergeKind::Collapse => MergeMode::Collapse,
                MergeKind::First => MergeMode::First(end(clicked[0])?),
                MergeKind::Last => MergeMode::Last(end(clicked[1])?),
                MergeKind::Distance => unreachable!(),
            };
            result.merge_vertices(&as_vertices, mode)?
        }
    };
    let removed = mesh.positions.len().saturating_sub(result.positions.len());
    Ok((result, out, removed))
}

impl Studio {
    /// The object and cage mesh the edit menus act on, or why not.
    fn menu_target(&mut self, cx: &mut Context<Self>) -> Option<(u64, Mesh)> {
        self.end_live_tool(cx);
        if !self.mesh_editing() {
            self.status = "Edit a mesh first · Tab enters Edit mode".into();
            cx.notify();
            return None;
        }
        let id = self.selected?;
        Some((id, self.scene.object_mesh(id)?.clone()))
    }

    /// Store `mesh` as one undo step and select `selection`. A mesh that
    /// comes back unchanged only reports `status`: a step that does nothing
    /// would erase redo and mark the file as changed.
    fn commit_mesh(
        &mut self,
        id: u64,
        mesh: Mesh,
        selection: Option<&MeshSelection>,
        status: String,
        cx: &mut Context<Self>,
    ) {
        if self.scene.object_mesh(id) == Some(&mesh) {
            self.status = status;
            cx.notify();
            return;
        }
        self.history.checkpoint(&self.scene);
        *self.scene.object_mesh_mut(id).unwrap() = mesh;
        match selection {
            Some(selection) => self.set_mesh_selection(selection),
            None => self.clear_components(),
        }
        self.mark_edited();
        self.status = status;
        self.invalidate(true, cx);
    }

    pub(crate) fn merge_selection(&mut self, kind: MergeKind, cx: &mut Context<Self>) {
        let Some((id, mesh)) = self.menu_target(cx) else {
            return;
        };
        let elements = self.component_elements();
        if elements.is_empty() {
            self.status = "Select vertices to merge".into();
            return;
        }
        match merge(&mesh, &elements, kind, self.clicked_ends()) {
            Ok((result, selection, removed)) => {
                let status = if removed == 0 {
                    "Nothing to merge · No vertices were close enough".into()
                } else {
                    format!(
                        "Removed {} · ⌘Z to undo",
                        plural(removed, "vertex", "vertices")
                    )
                };
                if removed > 0 && self.edit_mode != EditMode::Vertex && kind != MergeKind::Distance
                {
                    self.edit_mode = EditMode::Vertex;
                }
                self.commit_mesh(id, result, Some(&selection), status, cx);
            }
            Err(error) => self.status = error.to_string(),
        }
    }

    pub(crate) fn delete_domain(&mut self, domain: Domain, cx: &mut Context<Self>) {
        let Some((id, mesh)) = self.menu_target(cx) else {
            return;
        };
        let elements = domain_elements(
            &mesh,
            &self.component_elements(),
            domain,
            self.select_mode(),
        );
        if elements.is_empty() {
            self.status = "Select components to delete".into();
            return;
        }
        let mut result = mesh.clone();
        match result.delete_elements(&elements) {
            Ok(()) => {
                let removed_faces = mesh.faces.len().saturating_sub(result.faces.len());
                let status = format!(
                    "Deleted {} · {} removed · ⌘Z to undo",
                    match domain {
                        Domain::Vertices => plural(elements.len(), "vertex", "vertices"),
                        Domain::Edges => plural(elements.len(), "edge", "edges"),
                        Domain::Faces => plural(elements.len(), "face", "faces"),
                    },
                    plural(removed_faces, "face", "faces")
                );
                self.commit_mesh(id, result, None, status, cx);
            }
            Err(error) => self.status = error.to_string(),
        }
    }

    pub(crate) fn dissolve_domain(&mut self, domain: Domain, cx: &mut Context<Self>) {
        let Some((id, mesh)) = self.menu_target(cx) else {
            return;
        };
        let elements = domain_elements(
            &mesh,
            &self.component_elements(),
            domain,
            self.select_mode(),
        );
        if elements.is_empty() {
            self.status = "Select components to dissolve".into();
            return;
        }
        let selection = MeshSelection::from_elements(&elements);
        let mut result = mesh.clone();
        let report = match domain {
            Domain::Vertices => {
                result.dissolve_vertices(&selection, &DissolveVerticesOptions::default())
            }
            Domain::Edges => result.dissolve_edges(&selection, &DissolveEdgesOptions::default()),
            Domain::Faces => result.dissolve_faces(&selection, &DissolveFacesOptions::default()),
        };
        match report {
            Ok(report) => {
                let mut status = format!(
                    "Dissolved · {} and {} removed",
                    plural(report.faces_removed, "face", "faces"),
                    plural(report.vertices_removed, "vertex", "vertices")
                );
                if report.skipped > 0 {
                    status.push_str(&format!(" · {} kept the surface whole", report.skipped));
                }
                status.push_str(" · ⌘Z to undo");
                self.commit_mesh(id, result, Some(&report.selection), status, cx);
            }
            Err(error) => self.status = error.to_string(),
        }
    }

    /// Mark or clear seams (`seam`) or sharp edges on the selected edges.
    pub(crate) fn mark_edges(&mut self, seam: bool, mark: bool, cx: &mut Context<Self>) {
        let Some((id, mesh)) = self.menu_target(cx) else {
            return;
        };
        let edges = MeshSelection::from_elements(&self.component_elements())
            .flush(&mesh, self.select_mode())
            .edges;
        if edges.is_empty() {
            self.status = "Select edges first".into();
            return;
        }
        let mut result = mesh;
        let outcome = if seam {
            result.set_seams(edges.iter().copied(), mark)
        } else {
            result.set_sharp_edges(edges.iter().copied(), mark)
        };
        match outcome {
            Ok(()) => {
                let selection = MeshSelection::from_elements(&self.component_elements());
                let status = format!(
                    "{} {} on {}",
                    if mark { "Marked" } else { "Cleared" },
                    if seam { "seam" } else { "sharp" },
                    plural(edges.len(), "edge", "edges")
                );
                self.commit_mesh(id, result, Some(&selection), status, cx);
            }
            Err(error) => self.status = error.to_string(),
        }
    }

    /// Faces the UV operators target: the selected faces, or every face.
    fn uv_faces(&self) -> BTreeSet<usize> {
        self.selected_faces()
    }

    fn finish_uv(
        &mut self,
        id: u64,
        result: anyhow::Result<Mesh>,
        what: &str,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(mesh) => {
                let selection = MeshSelection::from_elements(&self.component_elements());
                let islands = mesh.uv_islands(&self.uv_faces(), mesh.attributes.active_uv_map);
                let status = format!(
                    "{what} · {} · ⌥U shows the UV editor",
                    plural(islands.len(), "island", "islands")
                );
                self.commit_mesh(id, mesh, Some(&selection), status, cx);
            }
            Err(error) => {
                self.status = error.to_string();
                cx.notify();
            }
        }
    }

    /// Unwrap on a background thread: a chart of 100,000 triangles takes the
    /// solver many seconds. The result is one undo step once it is done, and
    /// Esc calls it off.
    pub(crate) fn uv_unwrap(&mut self, conformal: bool, cx: &mut Context<Self>) {
        if self.model.unwrapping.is_some() {
            self.status = "Still unwrapping · Esc cancels".into();
            cx.notify();
            return;
        }
        let Some((id, before)) = self.menu_target(cx) else {
            return;
        };
        let faces = self.uv_faces();
        let options = UnwrapOptions {
            method: if conformal {
                UnwrapMethod::Conformal
            } else {
                UnwrapMethod::AngleBased
            },
            ..Default::default()
        };
        let project = self.project_epoch;
        let cancel = Arc::new(AtomicBool::new(false));
        self.model.unwrapping = Some(cancel.clone());
        self.status = "Unwrapping… · Esc cancels".into();
        let task = cx.background_executor().spawn({
            let (mut mesh, cancel) = (before.clone(), cancel.clone());
            async move {
                mesh.unwrap_cancellable(&faces, &options, &cancel)
                    .map(|report| (mesh, report.flipped()))
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            // A drag or tool holds the scene it began with, and would put it
            // back without the new UVs.
            while this
                .read_with(cx, |s, _| s.holds_earlier_scene())
                .unwrap_or(false)
            {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(50))
                    .await;
            }
            let _ = this.update(cx, |s, cx| {
                let running = s
                    .model
                    .unwrapping
                    .take_if(|running| Arc::ptr_eq(running, &cancel));
                if running.is_none() || s.project_epoch != project {
                    // Cancelled, or the project it was for is closed.
                    cx.notify();
                    return;
                }
                if s.scene.object_mesh(id) != Some(&before) {
                    s.status = "The mesh changed while it was unwrapping. Unwrap it again".into();
                    cx.notify();
                    return;
                }
                let mut what = if conformal {
                    "Unwrapped (conformal)".to_owned()
                } else {
                    "Unwrapped (angle based)".to_owned()
                };
                let flipped = result.as_ref().map_or(0, |(_, flipped)| *flipped);
                if flipped > 0 {
                    what += &format!(
                        " · {} folded over, mark more seams",
                        plural(flipped, "triangle", "triangles")
                    );
                }
                s.finish_uv(id, result.map(|(mesh, _)| mesh), &what, cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// Call off a running unwrap. Returns whether there was one.
    pub(crate) fn cancel_unwrap(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(cancel) = self.model.unwrapping.take() else {
            return false;
        };
        cancel.store(true, Relaxed);
        self.status = "Unwrap cancelled".into();
        cx.notify();
        true
    }

    pub(crate) fn uv_project(&mut self, projection: Projection, cx: &mut Context<Self>) {
        let Some((id, mut mesh)) = self.menu_target(cx) else {
            return;
        };
        let faces = self.uv_faces();
        let result = match projection {
            Projection::Smart => mesh
                .smart_uv_project(&faces, &SmartProjectOptions::default())
                .map(|_| ()),
            Projection::Cube => mesh.cube_project(&faces, &CubeProjectOptions::default()),
            Projection::Cylinder => mesh.cylinder_project(&faces, &WrapProjectOptions::default()),
            Projection::Sphere => mesh.sphere_project(&faces, &WrapProjectOptions::default()),
        }
        .map(|_| mesh);
        let what = match projection {
            Projection::Smart => "Smart UV project",
            Projection::Cube => "Cube projection",
            Projection::Cylinder => "Cylinder projection",
            Projection::Sphere => "Sphere projection",
        };
        self.finish_uv(id, result, what, cx);
    }

    pub(crate) fn uv_pack(&mut self, cx: &mut Context<Self>) {
        let Some((id, mut mesh)) = self.menu_target(cx) else {
            return;
        };
        if mesh.active_uv_map().is_none() {
            self.status = "Unwrap first · U opens the UV menu".into();
            return;
        }
        let faces = self.uv_faces();
        let result = mesh
            .pack_uv_islands(&faces, &PackOptions::default())
            .map(|_| mesh);
        self.finish_uv(id, result, "Packed islands", cx);
    }

    /// Turn (a quarter turn counterclockwise) or mirror (left to right) the
    /// selected faces' UVs about the center of their bounds.
    pub(crate) fn uv_turn(&mut self, turn: bool, cx: &mut Context<Self>) {
        let Some((id, mut mesh)) = self.menu_target(cx) else {
            return;
        };
        let faces = self.uv_faces();
        let index = mesh.attributes.active_uv_map;
        let Some(map) = mesh.attributes.uv_maps.get_mut(index) else {
            self.status = "Unwrap first · U opens the UV menu".into();
            cx.notify();
            return;
        };
        let points: Vec<glam::Vec2> = faces
            .iter()
            .filter_map(|face| map.uvs.get(*face))
            .flatten()
            .copied()
            .collect();
        if points.is_empty() {
            self.status = "Select faces first · A selects all".into();
            cx.notify();
            return;
        }
        let min = points.iter().fold(glam::Vec2::MAX, |a, b| a.min(*b));
        let max = points.iter().fold(glam::Vec2::MIN, |a, b| a.max(*b));
        let pivot = (min + max) * 0.5;
        for face in &faces {
            for uv in map.uvs.get_mut(*face).into_iter().flatten() {
                let d = *uv - pivot;
                *uv = pivot
                    + if turn {
                        glam::Vec2::new(-d.y, d.x)
                    } else {
                        glam::Vec2::new(-d.x, d.y)
                    };
            }
        }
        self.finish_uv(
            id,
            Ok(mesh),
            if turn {
                "Rotated UVs 90°"
            } else {
                "Mirrored UVs"
            },
            cx,
        );
    }

    pub(crate) fn uv_average_scale(&mut self, cx: &mut Context<Self>) {
        let Some((id, mut mesh)) = self.menu_target(cx) else {
            return;
        };
        if mesh.active_uv_map().is_none() {
            self.status = "Unwrap first · U opens the UV menu".into();
            cx.notify();
            return;
        }
        let faces = self.uv_faces();
        let result = mesh.average_island_scale(&faces).map(|_| mesh);
        self.finish_uv(id, result, "Averaged island scale", cx);
    }

    pub(crate) fn uv_seams_from_islands(&mut self, cx: &mut Context<Self>) {
        let Some((id, mut mesh)) = self.menu_target(cx) else {
            return;
        };
        match mesh.seams_from_islands() {
            Ok(count) => {
                let selection = MeshSelection::from_elements(&self.component_elements());
                let status = format!("Marked {} from islands", plural(count, "seam", "seams"));
                self.commit_mesh(id, mesh, Some(&selection), status, cx);
            }
            Err(error) => self.status = error.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use supersolid_core::Primitive;

    #[test]
    fn merge_at_center_and_collapse_remove_vertices() {
        let mesh = Mesh::primitive(Primitive::Cube);
        let face = mesh.faces[0].clone();
        let elements: BTreeSet<_> = face.iter().map(|&v| MeshElement::Vertex(v)).collect();
        let (merged, _, removed) = merge(&mesh, &elements, MergeKind::Center, [None; 2]).unwrap();
        assert_eq!(removed, 3);
        assert_eq!(merged.positions.len(), mesh.positions.len() - 3);
        let (_, _, removed) = merge(&mesh, &elements, MergeKind::Distance, [None; 2]).unwrap();
        assert_eq!(removed, 0);
        let one: BTreeSet<_> = [MeshElement::Vertex(0)].into();
        assert!(merge(&mesh, &one, MergeKind::Center, [None; 2]).is_err());
    }

    #[test]
    fn merging_at_a_clicked_end_needs_the_order() {
        let mesh = Mesh::primitive(Primitive::Cube);
        let pair: BTreeSet<_> = [2, 3].map(MeshElement::Vertex).into();
        let at =
            |kind, clicked| merge(&mesh, &pair, kind, clicked).map(|(mesh, ..)| mesh.positions);
        let ends = [Some(3), Some(2)];
        assert!(
            at(MergeKind::First, ends)
                .unwrap()
                .contains(&mesh.positions[3])
        );
        assert!(
            at(MergeKind::Last, ends)
                .unwrap()
                .contains(&mesh.positions[2])
        );
        assert!(at(MergeKind::First, [None, Some(2)]).is_err());
        assert!(at(MergeKind::Last, [Some(3), Some(7)]).is_err());
    }

    #[test]
    fn domains_cover_only_what_is_selected() {
        let mesh = Mesh::primitive(Primitive::Cube);
        let count = |elements: &BTreeSet<_>, mode| {
            [Domain::Vertices, Domain::Edges, Domain::Faces]
                .map(|domain| domain_elements(&mesh, elements, domain, mode).len())
        };
        let face: BTreeSet<_> = [MeshElement::Face(0)].into();
        assert_eq!(count(&face, SelectMode::Face), [4, 4, 1]);
        // Two opposite faces touch every vertex, but not every edge or face.
        let caps: BTreeSet<_> = [MeshElement::Face(0), MeshElement::Face(1)].into();
        assert_eq!(count(&caps, SelectMode::Face), [8, 8, 2]);
        // So do four parallel edges.
        let ring: BTreeSet<_> = mesh
            .select_edge_ring(mesh.edges()[0])
            .unwrap()
            .to_elements(SelectMode::Edge);
        assert_eq!(count(&ring, SelectMode::Edge), [8, 4, 0]);
        // Selected vertices do stand for everything between them.
        let corners: BTreeSet<_> = (0..8).map(MeshElement::Vertex).collect();
        assert_eq!(count(&corners, SelectMode::Vertex), [8, 12, 6]);
    }
}
