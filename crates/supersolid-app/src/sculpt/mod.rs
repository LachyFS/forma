//! Sculpt mode: brushes that push a dense mesh around like clay.
//!
//! A session keeps a [`SculptMesh`] working copy of the selected mesh and,
//! when the renderer supports it, a [`LiveMesh`] the render worker draws in
//! place of the scene's copy, patching only the triangles a dab moved. The
//! scene mesh is written once per stroke, and the stroke becomes one
//! [`VertexDelta`](supersolid_core::VertexDelta) undo step that stores only
//! the vertices it touched. The scene revision does not change while
//! sculpting, so the renderer never rebuilds its geometry mid-stroke.
//!
//! Hooks other code calls (each a one-line call from a shared file):
//! - `Studio::sculpt_key` from `Studio::on_key`, before the other modes;
//! - `Studio::sculpt_before_command` from `Studio::execute`;
//! - `Studio::sculpt_mouse_down|move|up` from the viewport and the window's
//!   mouse-up handler;
//! - `Studio::sculpt_overlay` / `overlay::paint` from the viewport canvas;
//! - `Studio::sculpt_live` from the render request;
//! - `Studio::sculpt_render_scene` from `Studio::render_scene`;
//! - `Studio::follow_sculpted_object` from `Studio::invalidate`, for every
//!   scene change;
//! - `Studio::exit_sculpt` before another scene replaces this one, and
//!   `Studio::restart_sculpt_session` after an edit to the mesh from outside;
//! - `hud::rail`, `Studio::sculpt_chips`, `Studio::sculpt_dock` and
//!   `Studio::sculpt_section` from the shell;
//! - `Studio::sculpt_hints` from the status bar;
//! - `palette_commands`, `command_info`, `command_glyph`, `command_keywords`
//!   from the command list;
//! - `SculptField` through `Field::Sculpt` (value, commit, scrub).
#[cfg(not(target_family = "wasm"))]
pub(crate) mod capture;
pub(crate) mod hud;
mod input;
pub(crate) mod overlay;
#[cfg(test)]
mod session_tests;
#[cfg(not(target_family = "wasm"))]
pub(crate) mod smoke;

use crate::app::{Command, EditMode, Studio};
use crate::command_modifier;
use crate::ui::modes::ModeState;
use glam::{DVec3, Mat3};
use gpui::{Context, KeyDownEvent, Window};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use supersolid_core::sculpt::{
    Brush, BrushFalloff, BrushSettings, MaskEdit, SculptMesh, faces_for_voxel_size,
    voxel_size_for_faces,
};
use supersolid_core::{EvalMode, Mat4, Mesh, Restored, Scene, Vec3, VoxelRemeshOptions};
use supersolid_render::{Backend, LiveMesh, Matcap, RenderMode};

pub(crate) use input::{Adjust, Hover, Stroke};

/// Faces a suggested remesh aims for: dense enough for a head's features,
/// light enough to remesh in a moment.
const REMESH_FACES: usize = 120_000;
/// The densest mesh a sculpt session accepts (`Mesh::validate`'s limit).
const MAX_VERTICES: usize = 2_000_000;

/// Commands that drive Sculpt mode from the rail, top bar, keys and palette.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SculptCommand {
    /// Enter Sculpt mode on the selected mesh, or leave it (Ctrl Tab).
    Toggle,
    Exit,
    Brush(Brush),
    /// Work in the brush's second direction.
    SetSubtract(bool),
    ToggleSymmetry(usize),
    SetFalloff(BrushFalloff),
    /// Open or close the falloff list under the top bar.
    FalloffMenu,
    /// Shade the sculpt with another studio material.
    SetMatcap(Matcap),
    /// Open or close the matcap list under the top bar.
    MatcapMenu,
    ToggleFrontFaces,
    Mask(MaskEdit),
    /// Voxel remesh at the voxel size in the inspector.
    Remesh,
    /// One Catmull-Clark subdivision, for more detail with the same shape.
    Subdivide,
    /// Grow (true) or shrink the brush radius by a step (] and [).
    Radius(bool),
}

/// Numeric sculpt values, edited through `Field::Sculpt`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SculptField {
    /// Brush radius in screen pixels.
    Radius,
    /// Brush strength, 0 to 1.
    Strength,
    /// Dab spacing, percent of the radius.
    Spacing,
    /// Smoothing after each dab, 0 to 1.
    AutoSmooth,
    /// Voxel remesh size, in object units.
    VoxelSize,
}

impl SculptField {
    pub(crate) fn scrub_step(self) -> (f32, usize) {
        match self {
            Self::Radius => (1.0, 0),
            Self::Strength | Self::AutoSmooth => (0.005, 2),
            Self::Spacing => (0.5, 0),
            Self::VoxelSize => (0.0005, 4),
        }
    }

    /// The next field in Tab order.
    pub(crate) fn next(self, backwards: bool) -> Self {
        const ORDER: [SculptField; 4] = [
            SculptField::Radius,
            SculptField::Strength,
            SculptField::Spacing,
            SculptField::AutoSmooth,
        ];
        let Some(index) = ORDER.iter().position(|f| *f == self) else {
            return self;
        };
        let len = ORDER.len();
        ORDER[if backwards {
            (index + len - 1) % len
        } else {
            (index + 1) % len
        }]
    }

    pub(crate) fn hint(self) -> &'static str {
        match self {
            Self::Radius => "Brush radius in screen pixels · F in the viewport",
            Self::Strength => "Brush strength from 0 to 1 · ⇧ F in the viewport",
            Self::Spacing => "Distance between dabs, percent of the radius",
            Self::AutoSmooth => "Smoothing after every dab, 0 to 1",
            Self::VoxelSize => "Voxel size for remeshing; smaller is denser",
        }
    }
}

/// Brush settings, remembered between sessions, plus the open session.
pub(crate) struct SculptState {
    pub session: Option<Session>,
    pub brush: Brush,
    /// Per brush, in `Brush::ALL` order. Symmetry and front faces are
    /// shared and live below.
    brushes: Vec<BrushSettings>,
    /// Brush radius in screen pixels.
    pub radius_px: f32,
    pub symmetry: [bool; 3],
    pub front_faces_only: bool,
    /// A voxel size the user typed; `None` follows the suggestion.
    pub voxel_size: Option<f32>,
    pub falloff_menu: bool,
    pub matcap_menu: bool,
    /// The studio material the sculpt is shaded with.
    pub matcap: Matcap,
    /// The rail lists brushes with their names, not just glyphs.
    pub rail_labels: bool,
    /// Remeshes and subdivisions started, over all sessions: the latest
    /// one's number.
    jobs: u64,
}

impl Default for SculptState {
    fn default() -> Self {
        Self {
            session: None,
            brush: Brush::Draw,
            brushes: Brush::ALL
                .into_iter()
                .map(BrushSettings::for_brush)
                .collect(),
            radius_px: 60.0,
            symmetry: [true, false, false],
            front_faces_only: true,
            voxel_size: None,
            falloff_menu: false,
            matcap_menu: false,
            matcap: Matcap::Clay,
            rail_labels: false,
            jobs: 0,
        }
    }
}

fn brush_index(brush: Brush) -> usize {
    Brush::ALL.iter().position(|b| *b == brush).unwrap_or(0)
}

impl SculptState {
    /// The settings a stroke with `brush` uses.
    pub(crate) fn settings(&self, brush: Brush) -> BrushSettings {
        let mut settings = self.brushes[brush_index(brush)].clone();
        settings.symmetry = self.symmetry;
        settings.front_faces_only = self.front_faces_only;
        settings
    }

    pub(crate) fn current(&self) -> BrushSettings {
        self.settings(self.brush)
    }

    pub(crate) fn brush_mut(&mut self) -> &mut BrushSettings {
        &mut self.brushes[brush_index(self.brush)]
    }

    /// Close the top bar's popovers.
    pub(crate) fn close_menus(&mut self) {
        self.falloff_menu = false;
        self.matcap_menu = false;
    }
}

/// Segments where a mirror plane cuts the mesh, with the normals of the
/// triangles they cross (the working copy's space).
type Slice = Rc<Vec<[Vec3; 3]>>;

/// One object being sculpted.
pub(crate) struct Session {
    pub object: u64,
    /// The working copy, stretched as the object is when that is uneven
    /// (`baked_stretch`).
    pub mesh: SculptMesh,
    /// The stretched working copy's positions and normals in the object's
    /// own space, as the live mesh takes them.
    unstretched: Option<(Vec<Vec3>, Vec<Vec3>)>,
    /// What the renderer draws instead of the scene mesh, when it can.
    pub live: Option<Arc<LiveMesh>>,
    /// Working copy to world, and back.
    pub transform: Mat4,
    pub inverse: Mat4,
    /// Polygons of the scene mesh, for the readouts.
    pub faces: usize,
    /// The shading mode before entering, restored on leaving.
    pub previous_mode: RenderMode,
    pub stroke: Option<Stroke>,
    pub hover: Option<Hover>,
    pub adjust: Option<Adjust>,
    /// A remesh or subdivision running in the background.
    pub busy: Option<Busy>,
    /// Scratch list of changed vertices.
    changed: Vec<u32>,
    /// Bumped whenever the working copy changes, for caches over it.
    revision: u64,
    /// Mirror plane slices by revision and axis (`overlay::mirror_slice`).
    mirror_cache: RefCell<Vec<(u64, usize, Slice)>>,
}

/// A mesh rebuild a session waits for. Dropping it, with its session,
/// abandons the rebuild.
pub(crate) struct Busy {
    pub label: &'static str,
    /// Its number in `SculptState::jobs`.
    job: u64,
    abandoned: Arc<AtomicBool>,
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.abandoned.store(true, Ordering::Relaxed);
    }
}

impl Session {
    /// Put the working copy where `world` puts the object.
    fn place(&mut self, world: Mat4) {
        self.transform = world * Mat4::from_mat3(self.mesh.unstretch());
        self.inverse = self.transform.inverse();
    }

    /// Give the working copy the stretch of an object whose shape changed
    /// since it was made. Only the brush needs it, so the start of a stroke
    /// asks for it: the timeline can change the shape on every frame.
    fn restretch(&mut self, scene: &Scene) {
        if keeps_circles_round(self.transform) {
            return;
        }
        let (Some(mesh), Some(world)) = (
            scene.object_mesh(self.object),
            scene.world_transform(self.object),
        ) else {
            return;
        };
        let stretch = baked_stretch(world);
        if stretch != self.mesh.stretch() && self.mesh.restretch(mesh, stretch).is_ok() {
            self.unstretched = unstretched(&self.mesh);
            self.revision += 1;
            self.place(world);
        }
    }

    /// Where the mirror plane across `axis` cuts the working copy, cached
    /// until it next changes.
    pub(crate) fn mirror_slice(&self, axis: usize) -> Slice {
        let mut cache = self.mirror_cache.borrow_mut();
        if let Some((_, _, slice)) = cache
            .iter()
            .find(|(revision, a, _)| *revision == self.revision && *a == axis)
        {
            return slice.clone();
        }
        cache.retain(|(revision, ..)| *revision == self.revision);
        let slice = Rc::new(overlay::mirror_slice(
            self.mesh.positions(),
            self.mesh.triangles(),
            self.mesh.unstretch().row(axis),
        ));
        cache.push((self.revision, axis, slice.clone()));
        slice
    }

    /// What to say while a remesh or subdivision runs.
    pub(crate) fn busy_label(&self) -> Option<&'static str> {
        self.busy.as_ref().map(|busy| busy.label)
    }

    pub(crate) fn is_coarse(&self) -> bool {
        self.mesh.is_coarse()
    }

    /// The voxel size a remesh suggests for this mesh.
    pub(crate) fn suggested_voxel_size(&self) -> f32 {
        let size = voxel_size_for_faces(self.mesh.surface_area(), REMESH_FACES);
        // Two significant digits read better in a field.
        round_significant(size, 2)
    }
}

/// Whether `matrix` only turns, mirrors, moves and evenly scales, to about
/// 0.1%: a brush that is round on one side of it is round on the other.
fn keeps_circles_round(matrix: Mat4) -> bool {
    let [x, y, z] = [matrix.x_axis, matrix.y_axis, matrix.z_axis].map(|axis| axis.truncate());
    let sizes = Vec3::new(x.length_squared(), y.length_squared(), z.length_squared());
    let slants = Vec3::new(x.dot(y), y.dot(z), z.dot(x)).abs();
    let size = sizes.max_element();
    size - sizes.min_element() <= size * 0.002 && slants.max_element() <= size * 0.001
}

/// The stretch the working copy of an object at `world` holds. Brushes are
/// round in the working copy, so uneven scale, and the shear a scaled parent
/// adds to a turned child, have to be in it for them to be round in the
/// world. An even scale only sizes them.
fn baked_stretch(world: Mat4) -> Mat3 {
    if keeps_circles_round(world) {
        return Mat3::IDENTITY;
    }
    // Take out the turn the matrix ends with, by making its axes square one
    // after the other. What is left is the scale of the object's own axes on
    // the diagonal, and their shear above it.
    let [x, y, z] = [world.x_axis, world.y_axis, world.z_axis].map(|a| a.truncate().as_dvec3());
    let across = x.normalize_or_zero();
    let up = (y - across * y.dot(across)).normalize_or_zero();
    let out = (z - across * z.dot(across) - up * z.dot(up)).normalize_or_zero();
    let stretch = Mat3::from_cols(
        DVec3::new(across.dot(x), 0.0, 0.0).as_vec3(),
        DVec3::new(across.dot(y), up.dot(y), 0.0).as_vec3(),
        DVec3::new(across.dot(z), up.dot(z), out.dot(z)).as_vec3(),
    );
    // A flattened object has no way back to its mesh.
    if stretch.is_finite() && stretch.determinant().is_normal() {
        stretch
    } else {
        Mat3::IDENTITY
    }
}

/// `Session::unstretched` for `mesh`.
fn unstretched(mesh: &SculptMesh) -> Option<(Vec<Vec3>, Vec<Vec3>)> {
    (mesh.stretch() != Mat3::IDENTITY).then(|| {
        (0..mesh.vertex_count())
            .map(|v| mesh.mesh_vertex(v))
            .unzip()
    })
}

fn round_significant(value: f32, digits: i32) -> f32 {
    if !value.is_finite() || value <= 0.0 {
        return value;
    }
    let scale = 10f32.powi(digits - 1 - value.log10().floor() as i32);
    (value * scale).round() / scale
}

/// Background mesh rebuilds.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Rebuild {
    Remesh(f32),
    Subdivide,
}

impl Studio {
    pub(crate) fn is_sculpting(&self) -> bool {
        self.sculpt.session.is_some()
    }

    /// The object being sculpted.
    pub(crate) fn sculpt_object(&self) -> Option<u64> {
        self.sculpt.session.as_ref().map(|s| s.object)
    }

    /// What the renderer should draw for the sculpted object.
    pub(crate) fn sculpt_live(&self) -> Option<Arc<LiveMesh>> {
        self.sculpt.session.as_ref()?.live.clone()
    }

    /// The Sculpt entry of the mode switcher.
    pub(crate) fn sculpt_mode_state(&self) -> ModeState {
        if self.is_sculpting() {
            return ModeState::Active;
        }
        match self.sculpt_target() {
            Ok(_) => ModeState::Available(Command::Sculpt(SculptCommand::Toggle)),
            Err(reason) => ModeState::Unavailable(reason),
        }
    }

    /// The object Sculpt mode would open on, or why there is none.
    fn sculpt_target(&self) -> Result<u64, &'static str> {
        let id = self.selected.ok_or("Select a mesh to sculpt it")?;
        let object = self.scene.object(id).ok_or("Select a mesh to sculpt it")?;
        if !object.data.is_editable_mesh() {
            return Err(if self.scene.object_part(id).is_some() {
                "Sculpt works on meshes. Convert to mesh first."
            } else {
                "Select a mesh to sculpt it"
            });
        }
        Ok(id)
    }

    /// The scene the renderer draws: the sculpted object without its
    /// modifiers, so brushes act on what you see.
    pub(crate) fn sculpt_render_scene(&self, scene: &mut Scene) {
        if let Some(id) = self.sculpt_object()
            && let Some(modifiers) = scene.object_modifiers_mut(id)
        {
            for modifier in modifiers {
                modifier.show_in_viewport = false;
            }
        }
    }

    pub(crate) fn enter_sculpt(&mut self, cx: &mut Context<Self>) {
        let id = match self.sculpt_target() {
            Ok(id) => id,
            Err(reason) => {
                self.status = reason.into();
                cx.notify();
                return;
            }
        };
        if self.is_drawing() {
            self.finish_draw(cx);
        }
        self.box_select = None;
        self.clear_components();
        self.edit_mode = EditMode::Object;
        self.select_objects([id].into_iter().collect(), Some(id));
        let previous_mode = self.settings.mode;
        if let Err(error) = self.start_sculpt_session(id, previous_mode) {
            self.status = error;
            cx.notify();
            return;
        }
        self.settings.mode = RenderMode::Solid;
        self.settings.sculpt_matcap = true;
        self.settings.matcap = self.sculpt.matcap;
        self.settings.show_mask = true;
        self.status = self.sculpt_welcome();
        // A new snapshot draws the object without modifiers; attaching the
        // live mesh rebuilds the renderer's geometry once.
        self.invalidate(true, cx);
    }

    fn sculpt_welcome(&self) -> String {
        let Some(session) = &self.sculpt.session else {
            return String::new();
        };
        if session.is_coarse() {
            "Sculpt mode · This mesh is coarse: remesh it for detail".into()
        } else {
            format!(
                "Sculpt mode · {} · Drag on the mesh to sculpt",
                self.sculpt.brush.label()
            )
        }
    }

    /// Build the working copy of `id`'s mesh. Keeps the previous shading
    /// mode to restore on leaving.
    fn start_sculpt_session(&mut self, id: u64, previous_mode: RenderMode) -> Result<(), String> {
        let mesh = self
            .scene
            .object_mesh(id)
            .ok_or("Select a mesh to sculpt it")?;
        if mesh.positions.len() > MAX_VERTICES {
            return Err("This mesh is too dense to sculpt".into());
        }
        let faces = mesh.faces.len();
        let world = self.scene.world_transform(id).unwrap_or(Mat4::IDENTITY);
        let sculpt = SculptMesh::with_stretch(mesh, baked_stretch(world));
        let unstretched = unstretched(&sculpt);
        let live = (self.renderer_backend != Backend::NativeMetal).then(|| {
            let (positions, normals) = unstretched
                .as_ref()
                .map_or((sculpt.positions(), sculpt.normals()), |(p, n)| (p, n));
            LiveMesh::new(id, positions, normals, sculpt.mask())
        });
        let mut session = Session {
            object: id,
            mesh: sculpt,
            unstretched,
            live,
            transform: world,
            inverse: world,
            faces,
            previous_mode,
            stroke: None,
            hover: None,
            adjust: None,
            busy: None,
            changed: Vec::new(),
            revision: 0,
            mirror_cache: RefCell::default(),
        };
        session.place(world);
        self.sculpt.session = Some(session);
        Ok(())
    }

    /// Keep the session on its object. The timeline, an agent or a parent
    /// can move the object while Sculpt mode is open, so every scene change
    /// calls this. A new stretch waits for the next stroke
    /// ([`Session::restretch`]).
    pub(crate) fn follow_sculpted_object(&mut self) {
        let Some(session) = self.sculpt.session.as_mut() else {
            return;
        };
        let Some(world) = self.scene.world_transform(session.object) else {
            return;
        };
        let before = session.transform;
        session.place(world);
        if session.transform != before {
            // The ring lies where the surface was; the pointer's next move
            // finds it again.
            session.hover = None;
        }
    }

    /// Whether the sculpted mesh shows in other objects too: they share it, or
    /// a modifier such as Boolean or Geometry Nodes reads it. The live view
    /// moves only the session's object, so they need a new snapshot of the
    /// scene.
    fn sculpt_shapes_other_objects(&self) -> bool {
        let Some(id) = self.sculpt_object() else {
            return false;
        };
        let mesh = self.scene.object(id).and_then(|object| object.mesh_id());
        let reads = |other: u64| {
            let modifiers = self.scene.object_modifiers(other).unwrap_or_default();
            modifiers
                .iter()
                .any(|m| m.is_active(EvalMode::Viewport) && m.referenced_meshes().contains(&id))
        };
        // An object that reads it through another one needs that other one to
        // read it first.
        mesh.is_some_and(|mesh| self.scene.mesh_users(mesh) > 1)
            || self.scene.objects.iter().any(|object| reads(object.id))
    }

    /// Rebuild the session after the scene mesh changed shape or topology
    /// (a remesh, a subdivision, a whole-scene undo). Leaves Sculpt mode if
    /// the object is gone.
    pub(crate) fn restart_sculpt_session(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.sculpt.session.as_ref() else {
            return;
        };
        let (id, previous_mode) = (session.object, session.previous_mode);
        let editable = self
            .scene
            .object(id)
            .is_some_and(|o| o.data.is_editable_mesh());
        if !editable {
            self.exit_sculpt(cx);
            return;
        }
        if let Err(error) = self.start_sculpt_session(id, previous_mode) {
            self.status = error;
            self.exit_sculpt(cx);
            return;
        }
        self.invalidate(true, cx);
    }

    pub(crate) fn exit_sculpt(&mut self, cx: &mut Context<Self>) {
        self.finish_sculpt_stroke(cx);
        let Some(session) = self.sculpt.session.take() else {
            return;
        };
        self.sculpt.close_menus();
        self.settings.sculpt_matcap = false;
        self.settings.show_mask = false;
        if self.settings.mode == RenderMode::Solid {
            self.settings.mode = session.previous_mode;
        }
        self.status = "Object mode".into();
        // Draw the scene mesh again, with its modifiers.
        self.invalidate(true, cx);
    }

    pub(crate) fn execute_sculpt(&mut self, command: SculptCommand, cx: &mut Context<Self>) {
        use SculptCommand as S;
        match command {
            S::FalloffMenu => self.sculpt.matcap_menu = false,
            S::MatcapMenu => self.sculpt.falloff_menu = false,
            _ => self.sculpt.close_menus(),
        }
        match command {
            S::Toggle => {
                if self.is_sculpting() {
                    self.exit_sculpt(cx);
                } else {
                    self.enter_sculpt(cx);
                }
            }
            S::Exit => self.exit_sculpt(cx),
            _ if !self.is_sculpting() => {
                // Settings may change from the palette before entering.
                self.enter_sculpt(cx);
                if self.is_sculpting() {
                    self.execute_sculpt(command, cx);
                }
                return;
            }
            S::Brush(brush) => {
                self.sculpt.brush = brush;
                // The inspector shows what the brush does; the status bar
                // only confirms the switch.
                self.status = format!("{} brush", brush.label());
            }
            S::SetSubtract(subtract) => {
                let brush = self.sculpt.brush;
                self.sculpt.brush_mut().subtract = subtract;
                if let Some((add, sub)) = brush.directions() {
                    self.status =
                        format!("{} · {}", brush.label(), if subtract { sub } else { add });
                }
            }
            S::ToggleSymmetry(axis) => {
                if let Some(on) = self.sculpt.symmetry.get_mut(axis) {
                    *on = !*on;
                    let name = ["X", "Y", "Z"][axis];
                    self.status = format!("{name} symmetry {}", if *on { "on" } else { "off" });
                }
            }
            S::SetFalloff(falloff) => {
                self.sculpt.brush_mut().falloff = falloff;
                self.status = format!("{} falloff", falloff.label());
            }
            S::FalloffMenu => self.sculpt.falloff_menu = !self.sculpt.falloff_menu,
            S::MatcapMenu => self.sculpt.matcap_menu = !self.sculpt.matcap_menu,
            S::SetMatcap(matcap) => {
                self.sculpt.matcap = matcap;
                self.settings.matcap = matcap;
                self.status = format!("{} matcap", matcap.label());
                // Shading changed: draw a new frame.
                self.invalidate(false, cx);
            }
            S::ToggleFrontFaces => {
                self.sculpt.front_faces_only = !self.sculpt.front_faces_only;
                self.status = if self.sculpt.front_faces_only {
                    "Brushes skip surfaces facing away"
                } else {
                    "Brushes reach through to the back"
                }
                .into();
            }
            S::Mask(edit) => self.edit_sculpt_mask(edit, cx),
            S::Remesh => {
                let size = self.sculpt_voxel_size();
                self.start_sculpt_rebuild(Rebuild::Remesh(size), cx);
            }
            S::Subdivide => self.start_sculpt_rebuild(Rebuild::Subdivide, cx),
            S::Radius(grow) => {
                let radius = self.sculpt.radius_px;
                self.sculpt.radius_px = if grow {
                    (radius * 1.15).max(radius + 1.0)
                } else {
                    (radius / 1.15).min(radius - 1.0)
                }
                .clamp(4.0, 600.0);
                self.status = format!("Radius {} px", self.sculpt.radius_px.round());
            }
        }
        cx.notify();
    }

    /// Mode-specific handling of shared commands. Returns true when the
    /// command was handled here. Commands Sculpt mode cannot run leave it
    /// first, then run.
    pub(crate) fn sculpt_before_command(
        &mut self,
        command: Command,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Command::Sculpt(command) = command {
            self.execute_sculpt(command, cx);
            return true;
        }
        if !self.is_sculpting() {
            return false;
        }
        self.sculpt.close_menus();
        match command {
            Command::Undo | Command::Redo => {
                self.sculpt_undo(command == Command::Redo, cx);
                true
            }
            Command::InvertSelection => {
                self.edit_sculpt_mask(MaskEdit::Invert, cx);
                true
            }
            Command::DeselectAll => {
                self.edit_sculpt_mask(MaskEdit::Clear, cx);
                true
            }
            Command::Subdivide => {
                self.start_sculpt_rebuild(Rebuild::Subdivide, cx);
                true
            }
            Command::FrameSelected => {
                self.frame_sculpt(cx);
                true
            }
            Command::Save
            | Command::SaveAs
            | Command::ViewFront
            | Command::ViewBack
            | Command::ViewRight
            | Command::ViewLeft
            | Command::ViewTop
            | Command::ViewBottom
            | Command::ViewPerspective
            | Command::ToggleProjection
            | Command::FrameAll
            | Command::SetMode(_)
            | Command::ToggleGrid
            | Command::ToggleMeasurements
            | Command::TogglePalette
            | Command::ToggleHelp
            | Command::ToggleTheme
            | Command::TogglePreviewSettings
            | Command::SetPreviewStudio(_)
            | Command::TogglePreviewWorld
            | Command::TogglePreviewAo
            | Command::LoadPreviewHdri
            | Command::ResetPreview
            | Command::ToggleViewportDenoise
            | Command::ToggleRenderDenoise
            | Command::ToggleFastDenoise
            | Command::SetDenoiseQuality(_)
            | Command::Dock(_) => {
                self.finish_sculpt_stroke(cx);
                false
            }
            _ => {
                self.exit_sculpt(cx);
                false
            }
        }
    }

    /// Frame the sculpted object.
    fn frame_sculpt(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &self.sculpt.session else {
            return;
        };
        let (low, high) = session.mesh.bounds();
        let corners = (0..8).map(|i| {
            session
                .transform
                .transform_point3(supersolid_core::Vec3::new(
                    if i & 1 == 0 { low.x } else { high.x },
                    if i & 2 == 0 { low.y } else { high.y },
                    if i & 4 == 0 { low.z } else { high.z },
                ))
        });
        let (minimum, maximum) = corners.fold(
            (
                supersolid_core::Vec3::splat(f32::INFINITY),
                supersolid_core::Vec3::splat(f32::NEG_INFINITY),
            ),
            |(a, b), p| (a.min(p), b.max(p)),
        );
        if !(minimum.is_finite() && maximum.is_finite()) {
            return;
        }
        let size = self.bounds.get().size;
        let aspect = f32::from(size.width) / f32::from(size.height).max(1.0);
        self.scene.camera.frame_in_viewport(
            (minimum + maximum) * 0.5,
            minimum.distance(maximum) * 0.5,
            aspect,
        );
        self.status = "Sculpt object focused".into();
        self.invalidate(false, cx);
    }

    /// Keys while sculpting, and Ctrl Tab from anywhere. Returns true when
    /// the key was handled.
    pub(crate) fn sculpt_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        if key == "tab" && mods.control && !mods.alt && !mods.shift {
            if !event.is_held {
                self.execute(Command::Sculpt(SculptCommand::Toggle), window, cx);
            }
            return true;
        }
        if !self.is_sculpting() {
            return false;
        }
        // F starts and ends sizing, Return and Space end it. A held key
        // repeats, and must neither undo its own press nor reach what the
        // key does elsewhere.
        if event.is_held
            && matches!(key, "f" | "enter" | "space")
            && !(mods.alt || mods.platform || mods.control)
        {
            return true;
        }
        if self.sculpt_adjust_key(key, cx) {
            return true;
        }
        if key == "escape" {
            if self.sculpt.falloff_menu || self.sculpt.matcap_menu {
                self.sculpt.close_menus();
                cx.notify();
                return true;
            }
            if self.cancel_sculpt_stroke(cx) {
                self.status = "Stroke cancelled".into();
                return true;
            }
            return false;
        }
        if mods.platform || mods.control {
            if command_modifier(mods) && key == "i" {
                self.execute(Command::InvertSelection, window, cx);
                return true;
            }
            return false;
        }
        let command = match key {
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" if !mods.alt && !mods.shift => {
                let index = key.parse::<usize>().unwrap_or(1) - 1;
                Brush::ALL
                    .get(index)
                    .map(|brush| SculptCommand::Brush(*brush))
            }
            "f" if !mods.alt => {
                self.begin_sculpt_adjust(mods.shift, cx);
                return true;
            }
            "[" => Some(SculptCommand::Radius(false)),
            "]" => Some(SculptCommand::Radius(true)),
            "a" if mods.alt => Some(SculptCommand::Mask(MaskEdit::Clear)),
            // Object and polygon tools would leave a half-finished sculpt;
            // they wait until Sculpt mode ends.
            "g" | "r" | "s" | "e" | "i" | "b" | "l" | "a" | "backspace" | "delete" | "d" => {
                self.status =
                    "Object and mesh tools pause while sculpting · Ctrl Tab leaves Sculpt mode"
                        .into();
                cx.notify();
                return true;
            }
            _ => None,
        };
        let Some(command) = command else {
            return false;
        };
        if !event.is_held {
            self.execute(Command::Sculpt(command), window, cx);
        }
        true
    }

    /// The voxel size Remesh uses now.
    pub(crate) fn sculpt_voxel_size(&self) -> f32 {
        let suggested = self
            .sculpt
            .session
            .as_ref()
            .map_or(0.05, Session::suggested_voxel_size);
        self.sculpt.voxel_size.unwrap_or(suggested)
    }

    /// About how many faces a remesh at the current voxel size makes.
    pub(crate) fn sculpt_remesh_faces(&self) -> usize {
        self.sculpt.session.as_ref().map_or(0, |session| {
            faces_for_voxel_size(session.mesh.surface_area(), self.sculpt_voxel_size())
        })
    }

    fn edit_sculpt_mask(&mut self, edit: MaskEdit, cx: &mut Context<Self>) {
        self.finish_sculpt_stroke(cx);
        let Some(session) = self.sculpt.session.as_mut() else {
            return;
        };
        if session.busy.is_some() {
            return;
        }
        let changed = session.mesh.edit_mask(edit);
        self.status = match (edit, changed) {
            (_, 0) => "The mask is unchanged".into(),
            (MaskEdit::Clear, _) => "Mask cleared".into(),
            (MaskEdit::Invert, _) => "Mask inverted".into(),
            (MaskEdit::Fill, _) => "Whole mesh masked".into(),
        };
        self.finish_sculpt_stroke(cx);
    }

    /// Send the vertices brushes changed to the renderer.
    pub(crate) fn sync_sculpt_view(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.sculpt.session.as_mut() else {
            return;
        };
        session.changed.clear();
        session.mesh.take_changed(&mut session.changed);
        if session.changed.is_empty() {
            return;
        }
        session.revision += 1;
        if let Some(live) = &session.live {
            let (positions, normals) = match &mut session.unstretched {
                Some((positions, normals)) => {
                    for &v in &session.changed {
                        let v = v as usize;
                        (positions[v], normals[v]) = session.mesh.mesh_vertex(v);
                    }
                    (&positions[..], &normals[..])
                }
                None => (session.mesh.positions(), session.mesh.normals()),
            };
            live.update(&session.changed, positions, normals, session.mesh.mask());
            self.invalidate(false, cx);
        }
    }

    /// Finish the stroke in progress: write it to the scene mesh as one undo
    /// step.
    pub(crate) fn finish_sculpt_stroke(&mut self, cx: &mut Context<Self>) {
        self.sync_sculpt_view(cx);
        let Some(session) = self.sculpt.session.as_mut() else {
            return;
        };
        session.stroke = None;
        let object = session.object;
        let Some(mut delta) = session.mesh.end_stroke(object) else {
            return;
        };
        let Some(mesh) = self.scene.object_mesh_mut(object) else {
            return;
        };
        if let Err(error) = session.mesh.write_stroke(mesh, &mut delta) {
            self.status = format!("Sculpt: {error:#}");
            self.exit_sculpt(cx);
            return;
        }
        let invalid = session.mesh.invalid_faces(mesh, &delta.indices);
        self.dirty = true;
        let live = session.live.is_some();
        if invalid.is_empty() {
            self.history.checkpoint_vertices(delta);
        } else {
            // A brush folded some polygons over. Split them into the
            // triangles the brush already works on; that changes the face
            // list, so the step stores the whole scene.
            let mut before = self.scene.clone();
            let mut restore = delta.clone();
            let split = restore.swap(&mut before).and_then(|()| {
                let mesh = self
                    .scene
                    .object_mesh_mut(object)
                    .ok_or_else(|| anyhow::anyhow!("The sculpted mesh is gone"))?;
                session.mesh.split_faces(mesh, &invalid)
            });
            match split {
                Ok(()) => {
                    self.history.checkpoint_owned(before);
                    session.faces = self.scene.object_mesh(object).map_or(0, |m| m.faces.len());
                    // Face indices moved: rebuild the working copy. The
                    // drawn triangles are the same, so the view keeps going.
                    if let Some(mesh) = self.scene.object_mesh(object) {
                        session.mesh = SculptMesh::with_stretch(mesh, session.mesh.stretch());
                        session.revision += 1;
                    }
                }
                Err(error) => {
                    // The stroke collapsed faces to nothing: take it back.
                    self.scene = before;
                    if let Some(mesh) = self.scene.object_mesh(object) {
                        let _ = session.mesh.sync_from(mesh, &delta.indices);
                    }
                    self.status = format!("The stroke was undone: {error:#}");
                    self.sync_sculpt_view(cx);
                }
            }
        }
        if !live || self.sculpt_shapes_other_objects() {
            // Without live updates the renderer only sees the scene.
            self.invalidate(true, cx);
        }
    }

    /// Put the stroke in progress back. Returns false when there is none.
    fn cancel_sculpt_stroke(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(session) = self.sculpt.session.as_mut() else {
            return false;
        };
        if session.stroke.take().is_none() {
            return false;
        }
        let object = session.object;
        if let Some(delta) = session.mesh.end_stroke(object)
            && let Some(mesh) = self.scene.object_mesh(object)
        {
            let _ = session.mesh.sync_from(mesh, &delta.indices);
        }
        self.sync_sculpt_view(cx);
        cx.notify();
        true
    }

    fn sculpt_undo(&mut self, redo: bool, cx: &mut Context<Self>) {
        self.cancel_sculpt_stroke(cx);
        if self
            .sculpt
            .session
            .as_ref()
            .is_some_and(|s| s.busy.is_some())
        {
            self.status = "Wait for the remesh to finish".into();
            return;
        }
        let keys = self.scene.animation.clone();
        let restored = if redo {
            self.history.redo_step(&mut self.scene)
        } else {
            self.history.undo_step(&mut self.scene)
        };
        let Some(restored) = restored else {
            self.status = if redo {
                "Nothing to redo"
            } else {
                "Nothing to undo"
            }
            .into();
            return;
        };
        self.anim
            .dock
            .forget_changed_keys(&keys, &self.scene.animation);
        self.dirty = true;
        self.status = if redo { "Redone" } else { "Undone" }.into();
        let object = self.sculpt_object();
        match restored {
            Restored::Vertices {
                object: id,
                indices,
            } if Some(id) == object => {
                let synced = match (self.scene.object_mesh(id), self.sculpt.session.as_mut()) {
                    (Some(mesh), Some(session)) => session.mesh.sync_from(mesh, &indices).is_ok(),
                    _ => false,
                };
                if !synced {
                    self.restart_sculpt_session(cx);
                    return;
                }
                let live = self.sculpt_live().is_some();
                if live {
                    self.sync_sculpt_view(cx);
                }
                if !live || self.sculpt_shapes_other_objects() {
                    self.invalidate(true, cx);
                }
            }
            _ => {
                self.refresh_graph_code();
                self.restore_render_preferences();
                self.restart_sculpt_session(cx);
            }
        }
    }

    /// Remesh or subdivide the sculpted mesh on a background thread, then
    /// replace it as one undo step.
    fn start_sculpt_rebuild(&mut self, rebuild: Rebuild, cx: &mut Context<Self>) {
        self.finish_sculpt_stroke(cx);
        let Some(session) = self.sculpt.session.as_mut() else {
            return;
        };
        if session.busy.is_some() {
            return;
        }
        let object = session.object;
        let Some(mesh) = self.scene.object_mesh(object).cloned() else {
            return;
        };
        if let Rebuild::Subdivide = rebuild
            && mesh.faces.len() * 4 > MAX_VERTICES
        {
            self.status = "Subdividing would pass two million faces; remesh instead".into();
            cx.notify();
            return;
        }
        let label = match rebuild {
            Rebuild::Remesh(_) => "Remeshing…",
            Rebuild::Subdivide => "Subdividing…",
        };
        self.sculpt.jobs += 1;
        let job = self.sculpt.jobs;
        let abandoned = Arc::new(AtomicBool::new(false));
        session.busy = Some(Busy {
            label,
            job,
            abandoned: abandoned.clone(),
        });
        self.status = label.into();
        let task = cx
            .background_executor()
            .spawn(async move { rebuild_mesh(&mesh, rebuild, &abandoned) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                s.finish_sculpt_rebuild(object, job, rebuild, result, cx)
            });
        })
        .detach();
        cx.notify();
    }

    fn finish_sculpt_rebuild(
        &mut self,
        object: u64,
        job: u64,
        rebuild: Rebuild,
        result: anyhow::Result<Mesh>,
        cx: &mut Context<Self>,
    ) {
        // Only the rebuild this session waits for may land: an earlier one
        // worked on the mesh as it was before later strokes.
        let Some(session) = self.sculpt.session.as_mut() else {
            return;
        };
        if session.busy.as_ref().is_none_or(|busy| busy.job != job) {
            return;
        }
        session.busy = None;
        let mesh = match result {
            Ok(mesh) => mesh,
            Err(error) => {
                self.status = format!("{error:#}");
                cx.notify();
                return;
            }
        };
        let faces = mesh.faces.len();
        let before = self.scene.clone();
        let Some(target) = self.scene.object_mesh_mut(object) else {
            return;
        };
        *target = mesh;
        self.history.checkpoint_owned(before);
        self.dirty = true;
        self.restart_sculpt_session(cx);
        self.status = match rebuild {
            Rebuild::Remesh(size) => format!(
                "Remeshed · {} faces at {} voxels",
                grouped(faces),
                crate::sketch::overlay::format_length(size)
            ),
            Rebuild::Subdivide => format!("Subdivided · {} faces", grouped(faces)),
        };
    }
}

impl Studio {
    /// A sculpt field's value in the units it shows.
    pub(crate) fn sculpt_field_value(&self, field: SculptField) -> Option<f32> {
        let settings = self.sculpt.current();
        Some(match field {
            SculptField::Radius => self.sculpt.radius_px,
            SculptField::Strength => settings.strength,
            SculptField::Spacing => settings.spacing * 100.0,
            SculptField::AutoSmooth => settings.auto_smooth,
            SculptField::VoxelSize => self.sculpt_voxel_size(),
        })
    }

    /// Whether the brush settings show `field`: painting a mask, smoothing
    /// and grabbing have nothing to smooth afterwards.
    pub(crate) fn sculpt_field_shown(&self, field: SculptField) -> bool {
        let brush = self.sculpt.brush;
        field != SculptField::AutoSmooth
            || !(brush.is_mask() || matches!(brush, Brush::Smooth | Brush::Grab))
    }

    pub(crate) fn sculpt_field_text(&self, field: SculptField) -> Option<String> {
        let value = self.sculpt_field_value(field)?;
        Some(match field {
            SculptField::Radius | SculptField::Spacing => format!("{}", value.round()),
            SculptField::Strength | SculptField::AutoSmooth => format!("{value:.2}"),
            SculptField::VoxelSize => crate::transform::format_precision_value(value),
        })
    }

    /// Apply typed or scrubbed text to a sculpt field. Brush settings are
    /// preferences, not document edits: they never enter the undo history.
    pub(crate) fn commit_sculpt_field(
        &mut self,
        field: SculptField,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        let parsed = match field {
            SculptField::Radius => crate::props::parse_with_units(text, &["px"]),
            SculptField::Spacing => crate::props::parse_with_units(text, &["%"]),
            SculptField::VoxelSize => crate::transform::distance_value(text),
            SculptField::Strength | SculptField::AutoSmooth => {
                crate::transform::numeric_value(text)
            }
        };
        let Some(value) = parsed.filter(|v| v.is_finite()) else {
            self.status = match field {
                SculptField::VoxelSize => "Enter a size, e.g. 0.01 or 5mm",
                _ => "Enter a number, e.g. 48 or (40+8)",
            }
            .into();
            cx.notify();
            return;
        };
        match field {
            SculptField::Radius => self.sculpt.radius_px = value.clamp(4.0, 600.0),
            SculptField::Strength => self.sculpt.brush_mut().strength = value.clamp(0.0, 1.0),
            SculptField::Spacing => {
                self.sculpt.brush_mut().spacing = (value / 100.0).clamp(0.02, 1.0)
            }
            SculptField::AutoSmooth => self.sculpt.brush_mut().auto_smooth = value.clamp(0.0, 1.0),
            SculptField::VoxelSize => {
                if value <= 0.0 {
                    self.status = "The voxel size must be more than zero".into();
                    cx.notify();
                    return;
                }
                self.sculpt.voxel_size = Some(value);
            }
        }
        self.active_field = None;
        cx.notify();
    }
}

fn rebuild_mesh(mesh: &Mesh, rebuild: Rebuild, abandoned: &AtomicBool) -> anyhow::Result<Mesh> {
    match rebuild {
        Rebuild::Remesh(voxel_size) => {
            let options = VoxelRemeshOptions {
                voxel_size,
                max_voxels: 1 << 27,
                ..VoxelRemeshOptions::default()
            };
            mesh.remeshed_voxel_cancellable(&options, abandoned)
        }
        Rebuild::Subdivide => {
            let mut mesh = mesh.clone();
            mesh.subdivide_checked()?;
            Ok(mesh)
        }
    }
}

/// `n` with thousands separators: 121,344.
pub(crate) fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{SculptField, grouped, round_significant};

    #[test]
    fn suggested_sizes_keep_two_significant_digits() {
        assert_eq!(round_significant(0.012345, 2), 0.012);
        assert_eq!(round_significant(0.98, 2), 0.98);
        assert_eq!(round_significant(123.0, 2), 120.0);
    }

    #[test]
    fn counts_group_thousands() {
        assert_eq!(grouped(7), "7");
        assert_eq!(grouped(1_000), "1,000");
        assert_eq!(grouped(121_344), "121,344");
        assert_eq!(grouped(1_015_808), "1,015,808");
    }

    #[test]
    fn tab_cycles_the_brush_fields() {
        assert_eq!(SculptField::Radius.next(false), SculptField::Strength);
        assert_eq!(SculptField::Radius.next(true), SculptField::AutoSmooth);
        assert_eq!(SculptField::VoxelSize.next(false), SculptField::VoxelSize);
    }
}
