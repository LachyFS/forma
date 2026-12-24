//! The component selection as one repaint needs it. The viewport, its
//! overlays, the inspector and the status bar all ask for the selected
//! elements, their vertices and their centre. Collecting those walks the
//! whole selection, so it happens once per change instead of once per ask.
use super::{EditMode, Studio};
use glam::Vec3;
use std::cell::OnceCell;
use std::collections::BTreeSet;
use std::rc::Rc;
use supersolid_core::MeshElement;

#[derive(Default)]
pub(crate) struct ShownComponents {
    pub elements: BTreeSet<MeshElement>,
    pub vertices: Vec<u32>,
    /// The vertices' world-space centre.
    pub center: Option<Vec3>,
    faces: OnceCell<BTreeSet<usize>>,
}

/// Two are equal when they hold the same elements. Cache keys hold them in
/// an `Rc`, whose comparison is one of pointers while nothing has changed.
impl PartialEq for ShownComponents {
    fn eq(&self, other: &Self) -> bool {
        self.elements == other.elements
    }
}
impl Eq for ShownComponents {}

impl ShownComponents {
    /// The selected faces; in the edge and vertex modes those whose corners
    /// are all selected.
    pub(crate) fn faces(&self, studio: &Studio) -> &BTreeSet<usize> {
        self.faces.get_or_init(|| studio.selected_faces())
    }
}

#[derive(PartialEq)]
pub(super) struct Key {
    selection: u64,
    scene: u64,
    mode: EditMode,
    object: Option<u64>,
    active: Option<MeshElement>,
}

pub(super) type Cache = std::cell::RefCell<Option<(Key, Rc<ShownComponents>)>>;

impl Studio {
    /// The component selection for drawing. Commands read the live selection
    /// instead: halfway through one, the scene may have changed without the
    /// new revision that tells this cache.
    pub(crate) fn shown_components(&self) -> Rc<ShownComponents> {
        let key = Key {
            selection: self.selection_version,
            scene: self.scene_revision,
            mode: self.edit_mode,
            object: self.selected,
            active: self.selected_element(),
        };
        let mut cache = self.shown_components.borrow_mut();
        if let Some((cached, shown)) = cache.as_ref()
            && *cached == key
        {
            return shown.clone();
        }
        let shown = Rc::new(ShownComponents {
            elements: self.component_elements(),
            vertices: self.component_vertices(),
            center: self
                .edit_mode
                .is_component()
                .then(|| self.selection_center())
                .flatten(),
            faces: OnceCell::new(),
        });
        *cache = Some((key, shown.clone()));
        shown
    }

    /// [`selection_center`](Self::selection_center) for drawing.
    pub(crate) fn shown_center(&self) -> Option<Vec3> {
        if self.edit_mode.is_component() {
            self.shown_components().center
        } else {
            self.selection_center()
        }
    }
}
