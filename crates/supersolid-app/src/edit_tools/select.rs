//! Selection tools on the cage: loops and rings (Alt-click, double-click),
//! more and less, and the shortest path (Ctrl-click).
use super::cage::sorted;
use crate::app::{EditMode, Studio};
use crate::platform_shortcut;
use glam::Vec2;
use gpui::Context;
use std::collections::BTreeSet;
use supersolid_core::{Mesh, MeshElement, MeshSelection, SelectMode, ShortestPathOptions};

/// Loop (or ring) through `edge` as elements of `mode`.
pub(crate) fn loop_elements(
    mesh: &Mesh,
    edge: [u32; 2],
    ring: bool,
    mode: EditMode,
) -> anyhow::Result<BTreeSet<MeshElement>> {
    let edge = sorted(edge);
    let selection = match mode {
        EditMode::Face => mesh.select_face_loop(edge)?,
        _ if ring => mesh.select_edge_ring(edge)?,
        _ => mesh.select_edge_loop(edge)?,
    };
    Ok(match mode {
        EditMode::Vertex => selection
            .touched_vertices(mesh)
            .into_iter()
            .map(MeshElement::Vertex)
            .collect(),
        EditMode::Edge => selection.to_elements(SelectMode::Edge),
        _ => selection.to_elements(SelectMode::Face),
    })
}

/// The shortest path from `from` to `to`, as elements of their kind.
pub(crate) fn path_elements(
    mesh: &Mesh,
    from: MeshElement,
    to: MeshElement,
) -> anyhow::Result<BTreeSet<MeshElement>> {
    let selection = mesh.shortest_path(from, to, &ShortestPathOptions::default())?;
    let mode = match to {
        MeshElement::Vertex(_) => SelectMode::Vertex,
        MeshElement::Edge(_) => SelectMode::Edge,
        MeshElement::Face(_) => SelectMode::Face,
    };
    Ok(selection.to_elements(mode))
}

/// One step of Select More (`grow`) or Select Less on `elements`.
pub(crate) fn grow_elements(
    mesh: &Mesh,
    elements: &BTreeSet<MeshElement>,
    mode: SelectMode,
    grow: bool,
) -> anyhow::Result<BTreeSet<MeshElement>> {
    let selection = MeshSelection::from_elements(elements).flush(mesh, mode);
    let result = if grow {
        mesh.select_more(&selection, mode, true)?
    } else {
        mesh.select_less(&selection, mode, true)?
    };
    Ok(result.to_elements(mode))
}

fn plural(count: usize, mode: EditMode) -> String {
    let (one, many) = match mode {
        EditMode::Vertex => ("vertex", "vertices"),
        EditMode::Edge => ("edge", "edges"),
        _ => ("face", "faces"),
    };
    crate::ui::format::plural(count, one, many)
}

impl Studio {
    pub(crate) fn grow_selection(&mut self, grow: bool, cx: &mut Context<Self>) {
        if !self.mesh_editing() {
            self.status = "Select more and less work on mesh components in Edit mode".into();
            return;
        }
        let elements = self.component_elements();
        if elements.is_empty() {
            self.status = "Select a component first".into();
            return;
        }
        let Some(cage) = self.selected_cage() else {
            return;
        };
        match grow_elements(cage.mesh, &elements, self.select_mode(), grow) {
            Ok(result) => {
                let count = result.len();
                self.set_components(result);
                self.status = format!(
                    "{} · {} selected",
                    if grow {
                        "Selected more"
                    } else {
                        "Selected less"
                    },
                    plural(count, self.edit_mode)
                );
                self.invalidate(false, cx);
            }
            Err(error) => self.status = error.to_string(),
        }
    }

    /// Loop or ring through the active edge.
    pub(crate) fn select_through_active(&mut self, ring: bool, cx: &mut Context<Self>) {
        let Some(edge) = self.selected_edge.filter(|_| self.mesh_editing()) else {
            self.status = format!(
                "Select an edge first, or {} an edge",
                if ring { "⌥⌘-click" } else { "⌥-click" }
            );
            return;
        };
        self.apply_loop(edge, ring, false, cx);
    }

    /// Alt-click and double-click: the loop (or ring) through the edge under
    /// `pointer`.
    pub(crate) fn select_loop_at(
        &mut self,
        pointer: Vec2,
        ring: bool,
        extend: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.mesh_editing() {
            return;
        }
        let Some((edge, _)) = self.pick_cage_edge(pointer) else {
            self.status = "Point at an edge to select its loop".into();
            cx.notify();
            return;
        };
        self.apply_loop(edge, ring, extend, cx);
    }

    fn apply_loop(&mut self, edge: [u32; 2], ring: bool, extend: bool, cx: &mut Context<Self>) {
        let Some(cage) = self.selected_cage() else {
            return;
        };
        match loop_elements(cage.mesh, edge, ring, self.edit_mode) {
            Ok(found) => {
                let count = found.len();
                let mut elements = if extend {
                    self.component_elements()
                } else {
                    BTreeSet::new()
                };
                elements.extend(found);
                self.set_components(elements);
                if self.edit_mode == EditMode::Edge {
                    self.selected_edge = Some(sorted(edge));
                }
                self.status = format!(
                    "{} · {}{}",
                    if ring { "Edge ring" } else { "Edge loop" },
                    plural(count, self.edit_mode),
                    if extend { " added" } else { "" }
                );
                self.invalidate(false, cx);
            }
            Err(error) => {
                self.status = error.to_string();
                cx.notify();
            }
        }
    }

    /// ⌘-click or Ctrl-click: select the shortest path from the active
    /// element to the one under `pointer`, keeping the rest of the selection.
    pub(crate) fn select_path_to(&mut self, pointer: Vec2, cx: &mut Context<Self>) {
        let Some(target) = self.pick_cage_element(pointer) else {
            self.status = platform_shortcut(
                "⌘-click a component to select the path to it",
                "Ctrl-click a component to select the path to it",
            )
            .into();
            cx.notify();
            return;
        };
        let mut elements = self.component_elements();
        let Some(from) = self.selected_element() else {
            elements.insert(target);
            self.set_clicked(elements, target);
            self.status = platform_shortcut(
                "⌘-click another component to select the path between",
                "Ctrl-click another component to select the path between",
            )
            .into();
            self.invalidate(false, cx);
            return;
        };
        let Some(cage) = self.selected_cage() else {
            return;
        };
        match path_elements(cage.mesh, from, target) {
            Ok(path) => {
                let count = path.len();
                elements.extend(path);
                self.set_clicked(elements, target);
                self.status = format!("Shortest path · {}", plural(count, self.edit_mode));
                self.invalidate(false, cx);
            }
            Err(error) => {
                self.status = error.to_string();
                cx.notify();
            }
        }
    }

    /// A click on `element` that leaves `elements` selected. The clicked
    /// element becomes the active one, and the clicks keep their order for
    /// the merge menu's At first and At last.
    pub(crate) fn set_clicked(&mut self, elements: BTreeSet<MeshElement>, element: MeshElement) {
        let mut clicks = std::mem::take(&mut self.model.clicks);
        if clicks.is_empty() && elements.len() > 1 {
            // Added to a selection made some other way, whose order is unknown.
            clicks.push(None);
        }
        clicks.retain(|click| {
            click.is_none_or(|clicked| clicked != element && elements.contains(&clicked))
        });
        if elements.contains(&element) {
            clicks.push(Some(element));
        }
        self.set_components(elements);
        if let Some(active) = clicks.last().copied().flatten() {
            self.set_active_element(active);
        }
        self.model.clicks = clicks;
    }

    /// The first and the last vertex clicked of those selected, where known.
    pub(crate) fn clicked_ends(&self) -> [Option<u32>; 2] {
        let vertex = |click: Option<&Option<MeshElement>>| match click {
            Some(Some(MeshElement::Vertex(v))) => Some(*v),
            _ => None,
        };
        [
            vertex(self.model.clicks.first()),
            vertex(self.model.clicks.last()),
        ]
    }

    fn set_active_element(&mut self, element: MeshElement) {
        self.selected_face = None;
        self.selected_edge = None;
        self.selected_vertex = None;
        match element {
            MeshElement::Face(i) => self.selected_face = Some(i),
            MeshElement::Edge(e) => self.selected_edge = Some(e),
            MeshElement::Vertex(v) => self.selected_vertex = Some(v),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid() -> Mesh {
        // A 3 x 3 quad grid in the XZ plane.
        let mut positions = Vec::new();
        for z in 0..4 {
            for x in 0..4 {
                positions.push(glam::Vec3::new(x as f32, 0., z as f32));
            }
        }
        let mut faces = Vec::new();
        for z in 0..3u32 {
            for x in 0..3u32 {
                let i = z * 4 + x;
                faces.push(vec![i, i + 4, i + 5, i + 1]);
            }
        }
        Mesh::new(positions, faces)
    }

    #[test]
    fn loops_rings_and_paths_follow_grid_lines() {
        let mesh = grid();
        let loop_edges = loop_elements(&mesh, [5, 6], false, EditMode::Edge).unwrap();
        assert_eq!(loop_edges.len(), 3, "{loop_edges:?}");
        let ring = loop_elements(&mesh, [5, 6], true, EditMode::Edge).unwrap();
        assert_eq!(ring.len(), 4, "{ring:?}");
        let faces = loop_elements(&mesh, [5, 6], false, EditMode::Face).unwrap();
        assert_eq!(faces.len(), 3, "{faces:?}");
        let path = path_elements(&mesh, MeshElement::Vertex(0), MeshElement::Vertex(3)).unwrap();
        assert_eq!(path.len(), 4);
    }

    #[test]
    fn more_and_less_grow_and_shrink_a_face_selection() {
        let mesh = grid();
        let one: BTreeSet<_> = [MeshElement::Face(4)].into();
        let more = grow_elements(&mesh, &one, SelectMode::Face, true).unwrap();
        assert_eq!(more.len(), 9);
        // As in Blender, the mesh border is not a selection border: less
        // shrinks from unselected neighbours, so start from a corner.
        let corner: BTreeSet<_> = [MeshElement::Face(0)].into();
        let more = grow_elements(&mesh, &corner, SelectMode::Face, true).unwrap();
        assert_eq!(more.len(), 4, "{more:?}");
        let less = grow_elements(&mesh, &more, SelectMode::Face, false).unwrap();
        assert_eq!(less, corner);
    }
}
