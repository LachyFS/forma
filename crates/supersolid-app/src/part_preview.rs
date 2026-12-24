//! Parts as they will be, drawn while the kernel still works on them.
//!
//! The document only ever holds exact kernel results. What the viewport draws
//! is a [`Snapshot`]: the document, plus [`MeshEdit`]s for meshes that are
//! behind it. A part whose features changed is drawn bent into its new shape
//! ([`supersolid_cad::preview`]) until its result arrives, and a modelling
//! tool's drag is drawn the same way without entering the document at all.
//! The render thread makes those meshes, so an edit costs the UI thread one
//! comparison of two feature lists.
//!
//! [`PartPreviews`] keeps what the bends start from: for every part (or
//! preview job of a tool) the newest exact mesh together with the version of
//! the part it was made from. During a drag that is often a version the
//! document has already left behind. Such a stale result never reaches the
//! document, but it is the closest exact shape there is.
use crate::app::Studio;
use crate::cad_tools::{Tool, preview_job};
use glam::Vec3;
use gpui::Context;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use supersolid_cad::{PartPreview, Recipe};
use supersolid_core::{PartData, Scene, SharedMesh};

/// What the render thread draws in place of a document mesh.
#[derive(Clone)]
pub(crate) enum MeshEdit {
    /// A kernel result newer than the document's, but not the wanted one.
    Exact(SharedMesh),
    /// The last exact mesh bent into the wanted shape.
    Bent(Recipe),
    /// An editable mesh with a polygon pushed or pulled by an offset.
    PushFace { face: usize, offset: Vec3 },
}

impl MeshEdit {
    /// The mesh to draw instead of `mesh`. `None` keeps it.
    fn apply(&self, mesh: &SharedMesh) -> Option<SharedMesh> {
        match self {
            Self::Exact(exact) => Some(exact.clone()),
            Self::Bent(recipe) => Some(recipe.mesh().unwrap_or_else(|| recipe.exact().clone())),
            Self::PushFace { face, offset } => {
                let mut pushed = supersolid_core::Mesh::clone(mesh);
                crate::cad_tools::push_mesh_face(&mut pushed, *face, *offset).ok()?;
                Some(SharedMesh::assume_valid(pushed))
            }
        }
    }
}

/// Everything the renderer draws, as of one change of the scene.
#[derive(Clone)]
pub(crate) struct Snapshot {
    /// No two snapshots share one. The renderer looks for changes to the scene
    /// only when this differs from the last it saw.
    pub revision: u64,
    pub scene: Scene,
    /// Meshes of `scene` to draw differently, by mesh id.
    pub edits: Vec<(u64, MeshEdit)>,
    /// Parts drawn as another version than their document mesh, as
    /// `(part, stamp)`: the edit shows exactly what that stamp describes.
    pub shows: Vec<(u64, u64)>,
    /// The candidate a modelling tool shows, by its part's stamp.
    pub candidate: Option<u64>,
}

impl Snapshot {
    pub fn new(scene: Scene) -> Self {
        static REVISION: AtomicU64 = AtomicU64::new(1);
        Self {
            revision: REVISION.fetch_add(1, Ordering::Relaxed),
            scene,
            edits: Vec::new(),
            shows: Vec::new(),
            candidate: None,
        }
    }

    /// Draws `edit` in place of `part`'s mesh. A part without one yet gets
    /// `exact`, which the edit starts from.
    fn edit_part(&mut self, part: &PartData, exact: &SharedMesh, edit: MeshEdit) {
        let mut mesh = crate::cad::part_mesh(&self.scene, part.id);
        if mesh.is_none() {
            let _ = self.scene.set_shared_part_tessellation(
                part.id,
                part.stamp,
                Some(exact.clone()),
                Vec::new(),
            );
            mesh = crate::cad::part_mesh(&self.scene, part.id);
        }
        if let Some(mesh) = mesh {
            self.edits.retain(|(id, _)| *id != mesh);
            self.edits.push((mesh, edit));
        }
    }

    /// The scene with its edits made. Render thread only.
    pub fn drawn(&self) -> Scene {
        let mut scene = self.scene.clone();
        for (id, edit) in &self.edits {
            if let Some(data) = scene.mesh_mut(*id)
                && let Some(mesh) = edit.apply(&data.mesh)
            {
                data.mesh = mesh;
            }
        }
        scene
    }
}

/// Versions sent to the kernel and not answered yet, at most. The host keeps
/// one running and one queued, and never answers those it dropped between.
const MOST_SENT: usize = 32;

/// The exact meshes previews start from, by kernel job: a part's id, or a
/// tool's preview job for it.
#[derive(Default)]
pub(crate) struct PartPreviews {
    jobs: HashMap<u64, Versions>,
}

#[derive(Default)]
struct Versions {
    exact: Option<PartPreview>,
    sent: VecDeque<PartData>,
}

impl PartPreviews {
    /// The kernel was asked for `part` under `job`.
    pub fn sent(&mut self, job: u64, part: PartData) {
        let sent = &mut self.jobs.entry(job).or_default().sent;
        if sent.len() == MOST_SENT {
            sent.pop_front();
        }
        sent.push_back(part);
    }

    /// The kernel answered for the version stamped `stamp`. Without a mesh
    /// (it failed, or left features out) previews go on from the last one.
    pub fn received(&mut self, job: u64, stamp: u64, mesh: Option<SharedMesh>) {
        let Some(versions) = self.jobs.get_mut(&job) else {
            return;
        };
        let Some(at) = versions.sent.iter().position(|part| part.stamp == stamp) else {
            return;
        };
        let part = versions.sent.drain(..=at).next_back();
        if let (Some(mesh), Some(part)) = (mesh, part) {
            versions.exact = Some(PartPreview::new(mesh, part));
        }
    }

    /// `mesh` is exactly what `part` describes.
    pub fn start_from(&mut self, part: &PartData, mesh: &SharedMesh) {
        let versions = self.jobs.entry(part.id).or_default();
        if versions.exact.as_ref().map(PartPreview::stamp) != Some(part.stamp) {
            versions.exact = Some(PartPreview::new(mesh.clone(), part.clone()));
        }
    }

    /// How to draw `part`, when its last exact mesh can be bent into it.
    pub fn bent(&mut self, job: u64, part: &PartData) -> Option<Recipe> {
        self.jobs.get_mut(&job)?.exact.as_mut()?.between(part)
    }

    /// The newest exact mesh, and the stamp of the version it shows.
    pub fn exact(&self, job: u64) -> Option<(&SharedMesh, u64)> {
        let exact = self.jobs.get(&job)?.exact.as_ref()?;
        Some((exact.exact(), exact.stamp()))
    }

    /// A tool's candidate for `job` became the document's `part`.
    pub fn adopt(&mut self, job: u64, part: u64) {
        if let Some(versions) = self.jobs.remove(&job)
            && let Some(exact) = versions.exact
        {
            self.jobs.entry(part).or_default().exact = Some(exact);
        }
    }

    /// The tool that made candidates closed.
    pub fn forget_candidates(&mut self) {
        self.jobs
            .retain(|job, _| !crate::cad_tools::is_preview_job(*job));
    }

    /// Whether a tool's candidate can be drawn: one was evaluated.
    fn has_candidate(&self) -> bool {
        self.jobs.iter().any(|(job, versions)| {
            crate::cad_tools::is_preview_job(*job) && versions.exact.is_some()
        })
    }

    /// The edit that draws `part`, the exact mesh it starts from, and whether
    /// it shows `part` rather than something close.
    fn edit(&mut self, job: u64, part: &PartData) -> Option<(MeshEdit, SharedMesh, bool)> {
        let bent = self.bent(job, part);
        let (exact, stamp) = self.exact(job)?;
        let exact = exact.clone();
        Some(match bent {
            Some(recipe) => (MeshEdit::Bent(recipe), exact, true),
            None => (MeshEdit::Exact(exact.clone()), exact, stamp == part.stamp),
        })
    }

    /// Whether `part` needs no kernel result to be drawn.
    pub fn draws(&mut self, job: u64, part: &PartData) -> bool {
        self.edit(job, part).is_some_and(|(_, _, shows)| shows)
    }

    /// Another document took over: its parts have the old one's ids.
    pub fn clear(&mut self) {
        self.jobs.clear();
    }
}

impl Studio {
    /// What the renderer draws now: the document, its pending parts as they
    /// will be, and the candidate of a modelling tool.
    pub(crate) fn snapshot(&mut self) -> Snapshot {
        let mut scene = self.scene.clone();
        self.sculpt_render_scene(&mut scene);
        let mut snapshot = Snapshot::new(scene);
        for part in self.scene.parts.iter().filter(|part| part.is_pending()) {
            if self.scene.part_users(part.id) > 0
                && let Some((edit, exact, shows)) = self.cad.previews.edit(part.id, part)
            {
                snapshot.edit_part(part, &exact, edit);
                if shows {
                    snapshot.shows.push((part.id, part.stamp));
                }
            }
        }
        match self.cad_tool.tool.as_ref() {
            Some(Tool::Sketch(_)) => self.draw_sketch_candidate(&mut snapshot),
            Some(Tool::PushPull(_)) => self.draw_push_pull(&mut snapshot),
            _ => {}
        }
        snapshot
    }

    /// Adds the Extrude or Revolve candidate: the kernel's result when it is
    /// there, or the last one bent to the tool's distance.
    fn draw_sketch_candidate(&mut self, snapshot: &mut Snapshot) {
        let Some(Tool::Sketch(tool)) = self.cad_tool.tool.as_ref() else {
            return;
        };
        let finished = tool
            .preview
            .as_ref()
            .filter(|preview| preview.key == tool.preview_key())
            .and_then(|preview| Some((preview.stamp, preview.outcome.as_ref()?)))
            .filter(|(_, outcome)| !outcome.failed);
        if finished.is_none() && !self.cad.previews.has_candidate() {
            return;
        }
        let mut scene = snapshot.scene.clone();
        let Ok(applied) = tool.build_into(&mut scene) else {
            return;
        };
        if let Some((stamp, outcome)) = finished {
            let _ = scene.set_shared_part_tessellation(
                applied.part,
                stamp,
                outcome.mesh.clone(),
                outcome.issues.clone(),
            );
            let mesh = crate::cad::part_mesh(&scene, applied.part);
            snapshot.edits.retain(|(id, _)| Some(*id) != mesh);
            snapshot.scene = scene;
            snapshot.candidate = Some(stamp);
            return;
        }
        let part = scene.part(applied.part).unwrap().clone();
        if let Some((edit, exact, true)) = self.cad.previews.edit(preview_job(applied.part), &part)
        {
            snapshot.scene = scene;
            snapshot.edit_part(&part, &exact, edit);
            snapshot.candidate = Some(part.stamp);
        }
    }

    /// Moves the faces the Push/Pull tool holds, before it commits.
    fn draw_push_pull(&mut self, snapshot: &mut Snapshot) {
        let (parts, faces) = self.push_pull_candidates();
        for part in parts {
            if let Some((mesh, before)) = crate::cad::exact_version(&self.scene, part.id) {
                self.cad.previews.start_from(before, mesh);
            }
            if let Some((edit, exact, true)) = self.cad.previews.edit(part.id, &part) {
                snapshot.edit_part(&part, &exact, edit);
                snapshot.candidate = Some(part.stamp);
            }
        }
        for (mesh, face, offset) in faces {
            snapshot
                .edits
                .push((mesh, MeshEdit::PushFace { face, offset }));
        }
    }

    /// Draws the scene anew although the document is the same: a kernel
    /// result it waits for, or the candidate of a tool, has changed.
    pub(crate) fn refresh_view(&mut self, cx: &mut Context<Self>) {
        self.needs_snapshot = true;
        self.invalidate(false, cx);
    }

    /// Runs after everything that notifies the window. When a tool's
    /// candidate changed the viewport follows, and where the last kernel
    /// result cannot be bent into it the kernel is asked for one that can.
    pub(crate) fn follow_tool(&mut self, cx: &mut Context<Self>) {
        let state = match self.cad_tool.tool.as_ref() {
            Some(Tool::Sketch(tool)) => Some(tool.preview_key()),
            Some(Tool::PushPull(tool)) => tool.drawn_key(),
            _ => None,
        };
        if state == self.cad_tool.followed {
            return;
        }
        self.cad_tool.followed = state;
        let drawn = match self.cad_tool.tool.as_ref() {
            Some(Tool::Sketch(tool)) => {
                if tool.kind == crate::cad_tools::SketchToolKind::Extrude
                    && tool.drag.as_ref().is_some_and(|drag| drag.started())
                {
                    self.apply_sketch_preview(cx);
                }
                self.cad.previews.has_candidate()
            }
            Some(Tool::PushPull(_)) => self.cad_tool.followed.is_some(),
            _ => false,
        };
        if drawn || self.scene_snapshot.candidate.is_some() {
            self.refresh_view(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use supersolid_core::{
        FeatureKind, FeatureOperation, Mesh, Placement, Primitive, PrimitiveFeature, PrimitiveShape,
    };

    fn cuboid(height: f32) -> PartData {
        let mut part = PartData::new(3, "Box");
        part.push_feature(
            "Box",
            FeatureKind::Primitive(PrimitiveFeature {
                shape: PrimitiveShape::Box {
                    size: Vec3::new(1.0, height, 1.0),
                },
                placement: Placement::default(),
                operation: FeatureOperation::Join,
            }),
        );
        part
    }

    /// A box with vertices of its own on every face, as the kernel makes them.
    fn mesh(height: f32) -> SharedMesh {
        let source = Mesh::primitive(Primitive::Cube);
        let (low, high) = source.positions.iter().fold(
            (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
            |(low, high), &p| (low.min(p), high.max(p)),
        );
        let mut mesh = Mesh::default();
        for (group, face) in source.faces.iter().enumerate() {
            let at = mesh.positions.len() as u32;
            mesh.positions.extend(face.iter().map(|&v| {
                let unit = (source.positions[v as usize] - low) / (high - low) - 0.5;
                unit * Vec3::new(1.0, height, 1.0)
            }));
            mesh.faces.push((at..at + face.len() as u32).collect());
            mesh.groups.push(group as u32);
        }
        SharedMesh::new(mesh)
    }

    fn top(mesh: &Mesh) -> f32 {
        mesh.positions
            .iter()
            .fold(f32::NEG_INFINITY, |top, p| top.max(p.y))
    }

    #[test]
    fn previews_go_on_from_the_newest_answer_even_a_stale_one() {
        let mut previews = PartPreviews::default();
        assert!(previews.bent(3, &cuboid(1.0)).is_none());
        previews.start_from(&cuboid(1.0), &mesh(1.0));
        for height in [1.2, 1.4, 1.6] {
            previews.sent(3, cuboid(height));
        }
        let shown = |previews: &mut PartPreviews, height: f32| {
            let recipe = previews.bent(3, &cuboid(height)).unwrap();
            (top(recipe.exact()), top(&recipe.mesh().unwrap()))
        };
        let near = |(a, b): (f32, f32), (x, y): (f32, f32)| {
            assert!((a - x).abs() < 1.0e-4 && (b - y).abs() < 1.0e-4, "{a} {b}");
        };
        near(shown(&mut previews, 1.6), (0.5, 0.8));
        // 1.2 was replaced in the queue and never answered.
        previews.received(3, cuboid(1.4).stamp, Some(mesh(1.4)));
        near(shown(&mut previews, 1.8), (0.7, 0.9));
        // An answer nobody asked for, and a failure, change nothing.
        previews.received(3, cuboid(9.0).stamp, Some(mesh(9.0)));
        previews.received(3, cuboid(1.6).stamp, None);
        near(shown(&mut previews, 1.8), (0.7, 0.9));
        assert_eq!(previews.exact(3).unwrap().1, cuboid(1.4).stamp);
    }

    /// The renderer repeats its last picture for a revision it has seen, so a
    /// drag that reused one would leave the solid standing still.
    #[test]
    fn every_snapshot_has_a_revision_of_its_own() {
        let scene = Scene::default();
        let first = Snapshot::new(scene.clone());
        let second = Snapshot::new(scene);
        assert!(second.revision > first.revision);
    }

    #[test]
    fn a_committed_candidate_keeps_its_exact_mesh() {
        let mut previews = PartPreviews::default();
        let job = crate::cad_tools::preview_job(3);
        previews.sent(job, cuboid(1.0));
        previews.received(job, cuboid(1.0).stamp, Some(mesh(1.0)));
        previews.adopt(job, 3);
        assert!(previews.exact(job).is_none());
        assert!(previews.bent(3, &cuboid(2.0)).is_some());
        previews.clear();
        assert!(previews.bent(3, &cuboid(2.0)).is_none());
    }

    #[test]
    fn a_snapshot_draws_its_edits_and_leaves_the_document_alone() {
        let mut scene = Scene::default();
        let object = scene
            .objects
            .iter()
            .find(|o| o.data.is_editable_mesh())
            .unwrap()
            .id;
        let id = scene.object(object).unwrap().mesh_id().unwrap();
        scene.mesh_mut(id).unwrap().mesh = mesh(1.0);
        let mut previews = PartPreviews::default();
        previews.start_from(&cuboid(1.0), &mesh(1.0));
        let mut snapshot = Snapshot::new(scene.clone());
        assert_eq!(top(&snapshot.drawn().mesh(id).unwrap().mesh), 0.5);
        let recipe = previews.bent(3, &cuboid(2.0)).unwrap();
        snapshot.edits.push((id, MeshEdit::Bent(recipe)));
        let drawn = snapshot.drawn();
        assert!((top(&drawn.mesh(id).unwrap().mesh) - 1.0).abs() < 1.0e-4);
        assert_eq!(top(&scene.mesh(id).unwrap().mesh), 0.5);
        // The same edit drawn again is the same mesh: nothing to upload.
        assert_eq!(
            snapshot.drawn().mesh(id).unwrap().mesh.id(),
            drawn.mesh(id).unwrap().mesh.id()
        );
        snapshot.edits = vec![(id, MeshEdit::Exact(mesh(3.0)))];
        assert!((top(&snapshot.drawn().mesh(id).unwrap().mesh) - 1.5).abs() < 1.0e-4);
    }
}
