//! Edit-mode component selections.
//!
//! [`MeshSelection`] holds selected vertices, edges (sorted vertex pairs) and
//! faces (indices). Edit operators take a selection and return the selection
//! of the geometry they produced, *flushed* so that it is meaningful in every
//! select mode: selected faces imply their edges and vertices, and selected
//! edges imply their vertices. The app keeps its own `MeshElement` sets; use
//! [`MeshSelection::from_elements`] and [`MeshSelection::to_elements`].
use crate::{Mesh, MeshElement, attributes::edge_key};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Which component kind the user is selecting, as in Blender's select modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectMode {
    Vertex,
    Edge,
    Face,
}

/// Selected vertices, edges and faces of one mesh.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeshSelection {
    pub vertices: BTreeSet<u32>,
    /// Sorted `[low, high]` vertex pairs.
    pub edges: BTreeSet<[u32; 2]>,
    pub faces: BTreeSet<usize>,
}

impl MeshSelection {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.vertices.is_empty() && self.edges.is_empty() && self.faces.is_empty()
    }

    pub fn from_vertices(vertices: impl IntoIterator<Item = u32>) -> Self {
        Self {
            vertices: vertices.into_iter().collect(),
            ..Self::default()
        }
    }

    /// Edges are normalized to sorted pairs.
    pub fn from_edges(edges: impl IntoIterator<Item = [u32; 2]>) -> Self {
        Self {
            edges: edges.into_iter().map(|[a, b]| edge_key(a, b)).collect(),
            ..Self::default()
        }
    }

    pub fn from_faces(faces: impl IntoIterator<Item = usize>) -> Self {
        Self {
            faces: faces.into_iter().collect(),
            ..Self::default()
        }
    }

    /// Convert the app's element set.
    pub fn from_elements(elements: &BTreeSet<MeshElement>) -> Self {
        let mut selection = Self::default();
        for element in elements {
            match *element {
                MeshElement::Vertex(v) => {
                    selection.vertices.insert(v);
                }
                MeshElement::Edge([a, b]) => {
                    selection.edges.insert(edge_key(a, b));
                }
                MeshElement::Face(f) => {
                    selection.faces.insert(f);
                }
            }
        }
        selection
    }

    /// Elements of one select mode, for the app's component selection.
    pub fn to_elements(&self, mode: SelectMode) -> BTreeSet<MeshElement> {
        match mode {
            SelectMode::Vertex => self
                .vertices
                .iter()
                .map(|&v| MeshElement::Vertex(v))
                .collect(),
            SelectMode::Edge => self.edges.iter().map(|&e| MeshElement::Edge(e)).collect(),
            SelectMode::Face => self.faces.iter().map(|&f| MeshElement::Face(f)).collect(),
        }
    }

    /// Every vertex touched by the selection: selected vertices plus the
    /// endpoints of selected edges and the corners of selected faces.
    pub fn touched_vertices(&self, mesh: &Mesh) -> BTreeSet<u32> {
        let mut vertices = self.vertices.clone();
        for &[a, b] in &self.edges {
            vertices.insert(a);
            vertices.insert(b);
        }
        for &face in &self.faces {
            if let Some(face) = mesh.faces.get(face) {
                vertices.extend(face.iter().copied());
            }
        }
        vertices.retain(|&v| (v as usize) < mesh.positions.len());
        vertices
    }

    /// Selected edges plus the edges of selected faces.
    pub fn touched_edges(&self, mesh: &Mesh) -> BTreeSet<[u32; 2]> {
        let mut edges = self.edges.clone();
        for &face in &self.faces {
            if let Some(face) = mesh.faces.get(face) {
                for (k, &a) in face.iter().enumerate() {
                    edges.insert(edge_key(a, face[(k + 1) % face.len()]));
                }
            }
        }
        edges
    }

    /// Faces implied by the selection in `mode`: in vertex mode, faces whose
    /// vertices are all selected; in edge mode, faces whose edges are all
    /// selected; in face mode, the selected faces.
    pub fn implied_faces(&self, mesh: &Mesh, mode: SelectMode) -> BTreeSet<usize> {
        match mode {
            SelectMode::Face => self.faces.clone(),
            SelectMode::Vertex => {
                let vertices = self.touched_vertices(mesh);
                (0..mesh.faces.len())
                    .filter(|&f| mesh.faces[f].iter().all(|v| vertices.contains(v)))
                    .collect()
            }
            SelectMode::Edge => {
                let edges = self.touched_edges(mesh);
                (0..mesh.faces.len())
                    .filter(|&f| {
                        let face = &mesh.faces[f];
                        face.iter()
                            .enumerate()
                            .all(|(k, &a)| edges.contains(&edge_key(a, face[(k + 1) % face.len()])))
                    })
                    .collect()
            }
        }
    }

    /// Complete the selection from faces down: selected faces add their edges
    /// and vertices, and selected edges add their vertices.
    pub fn flush_down(&self, mesh: &Mesh) -> Self {
        let mut flushed = self.clone();
        flushed.edges = self.touched_edges(mesh);
        flushed.vertices = flushed.touched_vertices(mesh);
        flushed.faces.retain(|&f| f < mesh.faces.len());
        flushed
    }

    /// Blender's select flush for vertex mode: edges with both endpoints
    /// selected and faces with every vertex selected become selected.
    pub fn flush_from_vertices(&self, mesh: &Mesh) -> Self {
        let vertices = self.touched_vertices(mesh);
        let mut edges = BTreeSet::new();
        let mut faces = BTreeSet::new();
        for (index, face) in mesh.faces.iter().enumerate() {
            let mut all = true;
            for (k, &a) in face.iter().enumerate() {
                let b = face[(k + 1) % face.len()];
                if vertices.contains(&a) && vertices.contains(&b) {
                    edges.insert(edge_key(a, b));
                } else {
                    all = false;
                }
            }
            if all {
                faces.insert(index);
            }
        }
        Self {
            vertices,
            edges,
            faces,
        }
    }

    /// Blender's select flush for edge mode: selected edges add their
    /// vertices, and faces whose edges are all selected become selected.
    pub fn flush_from_edges(&self, mesh: &Mesh) -> Self {
        let edges = self.touched_edges(mesh);
        let faces = Self {
            edges: edges.clone(),
            ..Self::default()
        }
        .implied_faces(mesh, SelectMode::Edge);
        let mut selection = Self {
            vertices: BTreeSet::new(),
            edges,
            faces,
        };
        selection.vertices = selection.touched_vertices(mesh);
        selection
    }

    /// Flush according to `mode` (see the `flush_from_*` functions).
    pub fn flush(&self, mesh: &Mesh, mode: SelectMode) -> Self {
        match mode {
            SelectMode::Vertex => self.flush_from_vertices(mesh),
            SelectMode::Edge => self.flush_from_edges(mesh),
            SelectMode::Face => Self::from_faces(self.faces.iter().copied()).flush_down(mesh),
        }
    }

    /// Drop elements that do not exist in `mesh`.
    pub fn retain_valid(&mut self, mesh: &Mesh) {
        let count = mesh.positions.len() as u32;
        self.vertices.retain(|&v| v < count);
        self.faces.retain(|&f| f < mesh.faces.len());
        if !self.edges.is_empty() {
            let existing: BTreeSet<_> = mesh.edges().into_iter().collect();
            self.edges.retain(|e| existing.contains(e));
        }
    }

    /// Union with another selection.
    pub fn extend(&mut self, other: &Self) {
        self.vertices.extend(other.vertices.iter().copied());
        self.edges.extend(other.edges.iter().copied());
        self.faces.extend(other.faces.iter().copied());
    }
}
