use crate::code_editor::CodeEditor;
pub(crate) mod agent;
#[cfg(test)]
mod agent_tests;
#[cfg(any(test, target_family = "wasm"))]
mod autosave;
pub(crate) mod document;
mod field_input;
pub(crate) mod selection;
#[cfg(all(test, not(target_family = "wasm")))]
mod tests;
mod update_flow;
#[cfg(target_family = "wasm")]
mod web;
#[cfg(target_family = "wasm")]
use crate::platform::SceneFiles as _;
#[cfg(not(target_family = "wasm"))]
pub(crate) mod agent_smoke;
#[cfg(not(target_family = "wasm"))]
pub(crate) mod update_smoke;
use crate::exchange::{MeshImport, StlDialog, StlDirection, StlUnit};
use crate::part_preview::Snapshot;
use crate::platform::shown_path;
use crate::render_worker::{RenderWorker, Request};
use crate::shading_pie::ShadingPie;
use crate::theme::{Colors, Theme, ThemePicker};
use crate::{command_modifier, gesture_modifier, platform_shortcut};
use glam::{Vec2, Vec3};
use gpui::{prelude::*, *};
use std::collections::{BTreeSet, VecDeque};
use std::{
    cell::{Cell, OnceCell},
    path::PathBuf,
    rc::Rc,
    sync::Arc,
};
use supersolid_core::{
    DenoiseQuality, History, Material, MeshInstance, Object, Primitive, Scene, ShaderKind,
    TextureMapping, TextureSlot,
};
use supersolid_render::{Backend, Frame, PreviewSettings, RenderMode, RenderSettings, StudioLight};

/// Longest the first frame waits for the startup scene's part, so a slow or
/// failed CAD worker never keeps the viewport blank.
const STARTUP_HOLD: std::time::Duration = std::time::Duration::from_millis(1500);

/// Angles beyond this are wrapped: an f32 has no accuracy left to spare.
const MAX_TYPED_TURNS: f32 = 100.;

/// The status after an edit made while a project was being opened.
const OPEN_SKIPPED: &str = "Open skipped because the project changed · Open again to replace it";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Select,
    Move,
    Rotate,
    Scale,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditMode {
    Object,
    Face,
    Edge,
    Vertex,
}

impl EditMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Object => "Object",
            Self::Face => "Face",
            Self::Edge => "Edge",
            Self::Vertex => "Vertex",
        }
    }
    pub fn is_component(self) -> bool {
        self != Self::Object
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Name,
    Color(usize),
    Translation(usize),
    Rotation(usize),
    Scale(usize),
    Dimensions(usize),
    Roughness,
    Ior,
    NormalStrength,
    TextureScale(usize),
    TextureOffset(usize),
    Metallic,
    Emission,
    Exposure,
    WorldStrength,
    Samples,
    Bounces,
    DenoiseStart,
    PreviewRotation,
    PreviewStrength,
    PreviewOpacity,
    PreviewBlur,
    /// A parameter of the "adjust last operation" panel.
    CadAdjust(crate::cad_tools::AdjustParam),
    /// A value of the feature selected in the part timeline.
    Feature(crate::timeline::FeatureField),
    /// A material, light or render property (see `crate::props`).
    Prop(crate::props::Prop),
    /// Edit tool, modifier and proportional editing values.
    Model(crate::edit_tools::ModelField),
    /// Sculpt brush and remesh values.
    Sculpt(crate::sculpt::SculptField),
}

impl Field {
    /// Whether the value belongs to the selected object, rather than to the
    /// view, the scene, a brush or a running tool.
    fn of_object(self) -> bool {
        use crate::edit_tools::ModelField;
        match self {
            Field::Exposure
            | Field::WorldStrength
            | Field::Samples
            | Field::Bounces
            | Field::DenoiseStart
            | Field::PreviewRotation
            | Field::PreviewStrength
            | Field::PreviewOpacity
            | Field::PreviewBlur
            | Field::CadAdjust(_)
            | Field::Sculpt(_)
            | Field::Model(ModelField::Tool(_) | ModelField::Radius) => false,
            Field::Prop(prop) => prop.of_object(),
            _ => true,
        }
    }

    /// Fields edited as free text rather than numeric expressions.
    pub(crate) fn is_text(self) -> bool {
        matches!(
            self,
            Field::Name | Field::Feature(crate::timeline::FeatureField::Name)
        ) || matches!(self, Field::Prop(prop) if prop.is_text())
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    New,
    Open,
    Save,
    SaveAs,
    ImportObj,
    ExportObj,
    ImportStl,
    ExportStl,
    ImportGltf,
    ExportGltf,
    ExportImage,
    Add(Primitive),
    Select(u64),
    ToggleVisible(u64),
    Delete,
    Duplicate,
    Undo,
    Redo,
    FrameSelected,
    FrameAll,
    ViewFront,
    ViewBack,
    ViewRight,
    ViewLeft,
    ViewTop,
    ViewBottom,
    ViewPerspective,
    ToggleProjection,
    SetMode(RenderMode),
    SetTool(Tool),
    ToggleEdit,
    SetEditMode(EditMode),
    Extrude,
    Subdivide,
    Inset,
    Bevel,
    Triangulate,
    FlipNormals,
    RecalculateNormals,
    ApplyScale,
    ApplyRotationScale,
    CenterOrigin,
    SelectAll,
    DeselectAll,
    InvertSelection,
    SelectLinked,
    BoxSelect,
    ToggleGrid,
    ToggleMeasurements,
    ToggleViewportDenoise,
    ToggleRenderDenoise,
    ToggleFastDenoise,
    SetDenoiseQuality(DenoiseQuality),
    SetShader(ShaderKind),
    SetTextureMapping(TextureMapping),
    LoadTexture(TextureSlot),
    ClearTexture(TextureSlot),
    EditShader,
    ApplyShader,
    CloseShader,
    TogglePalette,
    ToggleTheme,
    ToggleHelp,
    CheckForUpdates,
    ToggleUpdates,
    DownloadUpdate,
    RestartUpdate,
    SkipUpdate,
    ToggleUpdateChecks,
    ToggleUpdateDownloads,
    TogglePreviewSettings,
    SetPreviewStudio(StudioLight),
    TogglePreviewWorld,
    TogglePreviewAo,
    LoadPreviewHdri,
    ResetPreview,
    Draw(crate::sketch::DrawCommand),
    Cad(crate::cad::CadCommand),
    CadTool(crate::cad_tools::ToolCommand),
    Timeline(crate::timeline::TimelineCommand),
    Anim(crate::anim::AnimCommand),
    /// A material, light or render action (see `crate::props`).
    Prop(crate::props::PropCommand),
    Model(crate::edit_tools::ModelCommand),
    Dock(crate::ui::dock::DockCommand),
    Sculpt(crate::sculpt::SculptCommand),
}

pub(crate) struct TransformDrag {
    pub tool: Tool,
    pub constraint: crate::transform::Constraint,
    pub motion: crate::transform::PointerMotion,
    pub pivot: Vec3,
    pub basis: glam::Mat3,
    pub mesh_tool: Option<crate::modelling::MeshTool>,
    pub mesh_faces: std::collections::BTreeSet<usize>,
    pub selection_before: std::collections::BTreeSet<supersolid_core::MeshElement>,
    pub selection_object_before: Option<u64>,
    pub selection_mode_before: EditMode,
    pub history_before: Option<Scene>,
    pub error: Option<String>,
    pub original: Object,
    pub objects: Vec<Object>,
    pub objects_before: std::collections::BTreeSet<u64>,
    pub before: Scene,
    pub numeric: String,
    pub numeric_replace: bool,
    pub modal: bool,
    pub changed: bool,
    pub vertices: Vec<u32>,
}

pub struct Studio {
    pub scene: Scene,
    pub history: History,
    pub selected: Option<u64>,
    pub objects_selected: std::collections::BTreeSet<u64>,
    pub selected_face: Option<usize>,
    pub edit_mode: EditMode,
    pub(crate) last_edit_mode: EditMode,
    pub selected_edge: Option<[u32; 2]>,
    pub selected_vertex: Option<u32>,
    pub components: std::collections::BTreeSet<supersolid_core::MeshElement>,
    /// Counts changes to the component selection.
    selection_version: u64,
    shown_components: selection::Cache,
    pub(crate) box_select: Option<crate::viewport::BoxSelection>,
    pub(crate) show_measurements: bool,
    pub(crate) measurement_cache: std::cell::RefCell<Option<crate::viewport::MeasurementCache>>,
    local_dimension_cache: std::cell::RefCell<Option<(u64, Option<Vec3>)>>,
    pub settings: RenderSettings,
    pub samples: u32,
    /// Timing and Pause/Stop of the Rendered viewport's film.
    pub(crate) render_progress: crate::ui::render_progress::RenderProgress,
    pub denoised_generation: Option<u64>,
    pub denoise_error: Option<String>,
    pub render_ms: f64,
    pub device_name: String,
    pub status: String,
    pub project_name: String,
    pub dirty: bool,
    /// Counts changes to the document (see `mark_edited`), unlike
    /// `generation`, which also counts redraws.
    pub(crate) edits: u64,
    /// Views that edits set themselves, before and after each, for undo: an
    /// agent's, or an import's that framed what it brought in.
    edit_views: Vec<[supersolid_core::Camera; 2]>,
    /// Why the browser is not keeping this session, until it is again.
    pub(crate) autosave_problem: Option<String>,
    pub(crate) theme: Theme,
    pub(crate) theme_picker: Option<ThemePicker>,
    pub(crate) theme_path: Option<PathBuf>,
    pub palette_open: bool,
    pub(crate) palette_exports_only: bool,
    pub palette_query: String,
    pub palette_index: usize,
    pub help_open: bool,
    pub(crate) updates: crate::updater::Updater,
    pub preview_open: bool,
    pub preview_loading: bool,
    pub shader_editor: Option<Entity<CodeEditor>>,
    pub renderer_backend: Backend,
    pub shader_message: Option<String>,
    pub shader_compiling: bool,
    pub texture_loading: bool,
    pub(crate) shader_target: Option<u64>,
    pub(crate) shader_request_id: u64,
    /// The dock's node graph and code tabs.
    pub(crate) material_editor: crate::material_editor::MaterialEditor,
    texture_request_id: u64,
    pub(crate) panels: crate::ui::PanelState,
    pub(crate) shading_pie: Option<ShadingPie>,
    pub active_field: Option<(Field, String)>,
    /// The object that was selected when `active_field` opened.
    pub(crate) field_object: Option<u64>,
    /// Why typed text was just dropped, until the next frame adds it to
    /// whatever status the press or command that dropped it has set.
    dropped_text: Option<String>,
    pub(crate) stl_dialog: Option<StlDialog>,
    pub(crate) stl_unit: StlUnit,
    pub tool: Tool,
    pub render_error: Option<String>,
    /// The shader error of the last frame, so each is reported once.
    last_shader_error: Option<String>,
    pub(crate) focus: FocusHandle,
    pub(crate) bounds: Rc<Cell<Bounds<Pixels>>>,
    pub(crate) viewport_scale: f32,
    pub(crate) frame: Option<Frame>,
    pub(crate) frame_image: Option<Arc<RenderImage>>,
    /// The generation `frame` was rendered from.
    pub(crate) frame_generation: u64,
    /// The generation of the 3D frame the viewport last painted.
    pub(crate) painted_generation: Rc<Cell<u64>>,
    pub(crate) pacing: crate::frame_pacing::FramePacing,
    /// When the draw in progress began.
    pub(crate) draw_started: crate::platform::Instant,
    pub(crate) last_mouse: Vec2,
    /// Modifier keys held, from the last key change or pointer motion. On
    /// macOS a press with Ctrl does not carry it.
    pub(crate) held_modifiers: Modifiers,
    pub(crate) navigation: Option<(MouseButton, crate::viewport::NavigationMode)>,
    pub(crate) trackpad_gesture: crate::viewport::TrackpadGesture,
    pub(crate) transform_drag: Option<TransformDrag>,
    pub(crate) sketch: crate::sketch::SketchState,
    #[cfg(target_os = "macos")]
    _pinch_monitor: Option<crate::trackpad::PinchMonitor>,
    worker: RenderWorker,
    pub(crate) path: Option<PathBuf>,
    pub(crate) scene_revision: u64,
    pub(crate) surface_query: OnceCell<supersolid_core::SurfaceQuery>,
    pub(crate) generation: u64,
    field_replace: bool,
    /// Where the text being composed begins, in the open field.
    field_marked: Option<usize>,
    field_input_ready: Rc<Cell<bool>>,
    exporting: bool,
    prompt_open: bool,
    pub(crate) scene_snapshot: Arc<Snapshot>,
    needs_render: bool,
    pub(crate) needs_snapshot: bool,
    pub(crate) project_epoch: u64,
    saving: bool,
    /// The saves asked for while one runs, in order.
    save_next: VecDeque<document::NextSave>,
    /// Closing, New or Open, waiting for the running save.
    after_save: Option<document::AfterSave>,
    pub(crate) window_handle: AnyWindowHandle,
    /// What had the keyboard before the palette, help or theme picker took it.
    overlay_return: Option<FocusHandle>,
    loading: bool,
    exporting_obj: bool,
    exporting_stl: bool,
    exporting_gltf: bool,
    preview_load_id: u64,
    pub(crate) cad: crate::cad::CadState,
    pub(crate) cad_tool: crate::cad_tools::CadToolState,
    /// Polygon modelling tools, menus, modifier stack and UV editor.
    pub(crate) model: crate::edit_tools::ModelState,
    /// Sculpt mode: brush settings and the open session.
    pub(crate) sculpt: crate::sculpt::SculptState,
    /// Set at launch while the startup scene's part regenerates: the first
    /// presented frame waits for it (briefly) so the scene appears complete.
    startup_hold: Option<crate::platform::Instant>,
    pub(crate) anim: crate::anim::AnimState,
}

impl Studio {
    /// Joins GPU worker threads before process exit; see `RenderWorker::shutdown`.
    pub(crate) fn shutdown_renderer(&self) {
        self.worker.shutdown();
    }
}

impl Studio {
    pub fn new(
        backend: Backend,
        theme_path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (theme, theme_error) = match theme_path.as_deref().map(Theme::load).transpose() {
            Ok(theme) => (theme.unwrap_or_default(), None),
            Err(error) => (
                Theme::default(),
                Some(format!("Could not load color theme: {error}")),
            ),
        };
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let scene = crate::startup::studio_scene();
        let selected = crate::startup::hero(&scene);
        let (worker, notifications) = RenderWorker::new(backend);
        cx.on_release(|studio, cx| {
            if let Some(image) = studio.frame_image.take() {
                cx.drop_image(image, None);
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            while notifications.recv().await.is_ok() {
                if this.update(cx, |this, cx| this.receive_output(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        let entity = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            entity
                .update(cx, |s, cx| s.should_close(window, cx))
                .unwrap_or(true)
        });
        let scene_snapshot = Arc::new(Snapshot::new(scene.clone()));
        let render_sections = crate::ui::render_tab::RenderUi::remembered(theme_path.as_deref());
        let update_path = theme_path
            .as_ref()
            .and_then(|path| path.parent())
            .map(|path| path.join("updates.json"));
        let smoke_session = crate::platform::smoke_session();
        let (updates, update_events) = crate::updater::Updater::new(update_path, !smoke_session);
        let update_window = window.window_handle();
        cx.spawn(async move |this, cx| {
            while let Ok(event) = update_events.recv().await {
                match event {
                    crate::updater::Event::State(state) => {
                        if this
                            .update(cx, |s, cx| {
                                s.updates.receive(state);
                                cx.notify();
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    crate::updater::Event::Exit => {
                        let _ = update_window.update(cx, |_, window, _| window.remove_window());
                        break;
                    }
                }
            }
        })
        .detach();
        if !smoke_session {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(30))
                    .await;
                loop {
                    if this
                        .update(cx, |s, cx| {
                            s.updates.check(false);
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                    // Spread checks from different installations across a ten-minute window.
                    let jitter = crate::platform::process_id() as u64 % 600;
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(6 * 60 * 60 + jitter))
                        .await;
                }
            })
            .detach();
        }
        cx.observe_window_activation(window, |s, w, cx| {
            if !w.is_window_active() {
                // Keys let go of in another application are not reported.
                s.held_modifiers = Modifiers::default();
                s.close_shading_pie(cx);
                s.finish_panel_drag(cx);
            }
        })
        .detach();
        // What had the keyboard is no longer drawn, as when undo removes it.
        // Keys would reach nothing until the next click.
        cx.on_focus_lost(window, |s, w, cx| w.focus(&s.focus, cx))
            .detach();
        cx.observe_window_bounds(window, |s, w, cx| {
            s.viewport_scale = w.scale_factor();
            s.resize_viewport(cx);
            s.close_shading_pie(cx);
        })
        .detach();
        let mut studio = Self {
            scene,
            history: History::default(),
            selected,
            objects_selected: Default::default(),
            selected_face: None,
            edit_mode: EditMode::Object,
            last_edit_mode: EditMode::Face,
            selected_edge: None,
            selected_vertex: None,
            components: Default::default(),
            selection_version: 0,
            shown_components: Default::default(),
            box_select: None,
            show_measurements: false,
            measurement_cache: Default::default(),
            local_dimension_cache: Default::default(),
            settings: RenderSettings {
                edit_wireframe: false,
                edit_vertices: false,
                show_edges: true,
                light_viewport: false,
                ghost_scene: false,
                selection_rgb: 0,
                mode: RenderMode::MaterialPreview,
                width: 1000,
                height: 760,
                max_samples: 128,
                max_bounces: 8,
                exposure: 0.,
                show_grid: true,
                selected,
                preview: default_preview(),
                denoise: Default::default(),
                path_tracing: Default::default(),
                view_transform: supersolid_render::ViewTransform::Agx,
                ..Default::default()
            },
            samples: 0,
            render_progress: Default::default(),
            denoised_generation: None,
            denoise_error: None,
            render_ms: 0.,
            device_name: "Starting GPU renderer…".into(),
            status: theme_error.unwrap_or_else(|| {
                if selected.is_some() {
                    "Ready".into()
                } else {
                    "Ready · Select an object to begin".into()
                }
            }),
            project_name: "Studio study".into(),
            dirty: false,
            edits: 0,
            edit_views: Vec::new(),
            autosave_problem: None,
            theme,
            theme_picker: None,
            theme_path,
            palette_open: false,
            palette_exports_only: false,
            palette_query: String::new(),
            palette_index: 0,
            help_open: false,
            updates,
            preview_open: false,
            preview_loading: false,
            shader_editor: None,
            material_editor: crate::material_editor::MaterialEditor::new(cx),
            renderer_backend: backend,
            shader_message: None,
            shader_compiling: false,
            texture_loading: false,
            shader_target: None,
            shader_request_id: 0,
            texture_request_id: 0,
            panels: crate::ui::PanelState::with_render_sections(render_sections),
            shading_pie: None,
            active_field: None,
            field_object: None,
            dropped_text: None,
            stl_dialog: None,
            stl_unit: StlUnit::Millimetres,
            tool: Tool::Select,
            render_error: None,
            last_shader_error: None,
            focus,
            bounds: Rc::new(Cell::new(Bounds::default())),
            viewport_scale: window.scale_factor(),
            frame: None,
            frame_image: None,
            frame_generation: 0,
            painted_generation: Default::default(),
            pacing: Default::default(),
            draw_started: crate::platform::Instant::now(),
            last_mouse: Vec2::ZERO,
            held_modifiers: Modifiers::default(),
            navigation: None,
            trackpad_gesture: Default::default(),
            transform_drag: None,
            sketch: Default::default(),
            #[cfg(target_os = "macos")]
            _pinch_monitor: crate::trackpad::PinchMonitor::install(window, cx),
            worker,
            path: None,
            scene_revision: 1,
            surface_query: OnceCell::new(),
            generation: 0,
            field_replace: false,
            field_marked: None,
            field_input_ready: Default::default(),
            exporting: false,
            prompt_open: false,
            scene_snapshot,
            needs_render: false,
            needs_snapshot: false,
            project_epoch: 0,
            saving: false,
            save_next: VecDeque::new(),
            after_save: None,
            window_handle: window.window_handle(),
            overlay_return: None,
            loading: false,
            exporting_obj: false,
            exporting_stl: false,
            exporting_gltf: false,
            preview_load_id: 0,
            cad: crate::cad::CadState::new(cx),
            cad_tool: Default::default(),
            model: Default::default(),
            sculpt: Default::default(),
            startup_hold: Some(crate::platform::Instant::now()),
            anim: Default::default(),
        };
        cx.observe_self(|s, cx| s.follow_tool(cx)).detach();
        // The startup part has no tessellation yet; regenerate it now.
        studio.sync_parts();
        studio.restore_render_preferences();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(STARTUP_HOLD).await;
            let _ = this.update(cx, |s, cx| {
                if s.startup_hold.take().is_some() {
                    s.invalidate(false, cx);
                }
            });
        })
        .detach();
        studio.invalidate(false, cx);
        studio
    }

    pub(crate) fn theme_colors(&self) -> Colors {
        self.theme_picker
            .as_ref()
            .map_or(self.theme, ThemePicker::preview)
            .colors()
    }

    pub(crate) fn cancel_theme(&mut self, cx: &mut Context<Self>) {
        self.theme_picker = None;
        cx.notify();
    }

    pub(crate) fn apply_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        self.theme_picker = None;
        self.status = match self.theme_path.as_deref() {
            Some(path) => match theme.save(path) {
                Ok(()) => format!("Color theme · {}", theme.name()),
                Err(error) => format!(
                    "{} applied for this session · Could not save theme: {error}",
                    theme.name()
                ),
            },
            None => format!(
                "{} applied for this session · No preferences directory available",
                theme.name()
            ),
        };
        cx.notify();
    }

    pub(crate) fn selected_ids(&self) -> std::collections::BTreeSet<u64> {
        let mut ids = if self.edit_mode == EditMode::Object {
            self.objects_selected.clone()
        } else {
            Default::default()
        };
        ids.extend(self.selected);
        ids.retain(|id| {
            self.scene.object(*id).is_some_and(|o| o.selectable)
                && self.scene.is_effectively_visible(*id)
        });
        ids
    }

    /// Every selected object, hidden and locked ones too, as the outliner
    /// lists them. Only [`selected_ids`](Self::selected_ids) may be edited.
    pub(crate) fn listed_ids(&self) -> BTreeSet<u64> {
        let mut ids = if self.edit_mode == EditMode::Object {
            self.objects_selected.clone()
        } else {
            Default::default()
        };
        ids.extend(self.selected);
        ids.retain(|id| self.scene.object(*id).is_some());
        ids
    }

    pub(crate) fn select_objects(
        &mut self,
        ids: std::collections::BTreeSet<u64>,
        active: Option<u64>,
    ) {
        self.clear_components();
        self.selected = active
            .filter(|id| ids.contains(id))
            .or_else(|| ids.last().copied());
        self.objects_selected = ids;
        // A feature is a sub-selection of one part; object picks reset it.
        self.panels.timeline.clear_selection();
    }

    pub(crate) fn clear_components(&mut self) {
        self.selection_version += 1;
        self.components.clear();
        self.model.clicks.clear();
        self.selected_face = None;
        self.selected_edge = None;
        self.selected_vertex = None;
    }

    pub(crate) fn selected_element(&self) -> Option<supersolid_core::MeshElement> {
        use supersolid_core::MeshElement;
        match self.edit_mode {
            EditMode::Object => None,
            EditMode::Face => self.selected_face.map(MeshElement::Face),
            EditMode::Edge => self.selected_edge.map(MeshElement::Edge),
            EditMode::Vertex => self.selected_vertex.map(MeshElement::Vertex),
        }
    }

    pub(crate) fn component_elements(
        &self,
    ) -> std::collections::BTreeSet<supersolid_core::MeshElement> {
        if !self.edit_mode.is_component() {
            return Default::default();
        }
        let mut elements = self.components.clone();
        elements.extend(self.selected_element());
        elements
    }

    pub(crate) fn set_components(
        &mut self,
        elements: std::collections::BTreeSet<supersolid_core::MeshElement>,
    ) {
        self.clear_components();
        if let Some(element) = elements.last() {
            match *element {
                supersolid_core::MeshElement::Face(i) => self.selected_face = Some(i),
                supersolid_core::MeshElement::Edge(edge) => self.selected_edge = Some(edge),
                supersolid_core::MeshElement::Vertex(i) => self.selected_vertex = Some(i),
            }
        }
        self.components = elements;
    }

    pub(crate) fn all_components(
        &self,
    ) -> std::collections::BTreeSet<supersolid_core::MeshElement> {
        use supersolid_core::MeshElement;
        let Some(object) = self.selected_object() else {
            return Default::default();
        };
        match self.edit_mode {
            EditMode::Object => Default::default(),
            EditMode::Vertex => (0..object.mesh.positions.len() as u32)
                .map(MeshElement::Vertex)
                .collect(),
            EditMode::Edge => object
                .mesh
                .edges()
                .into_iter()
                .map(MeshElement::Edge)
                .collect(),
            EditMode::Face => (0..object.mesh.faces.len())
                .map(MeshElement::Face)
                .collect(),
        }
    }

    pub(crate) fn selected_faces(&self) -> std::collections::BTreeSet<usize> {
        let Some(object) = self.selected_object() else {
            return Default::default();
        };
        supersolid_core::MeshSelection::from_elements(&self.component_elements())
            .implied_faces(object.mesh, self.select_mode())
    }

    pub(crate) fn component_vertices(&self) -> Vec<u32> {
        let Some(object) = self.selected_object() else {
            return vec![];
        };
        self.component_elements()
            .iter()
            .flat_map(|element| element.vertex_indices(object.mesh))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub(crate) fn selection_center(&self) -> Option<Vec3> {
        if !self.edit_mode.is_component() {
            let centers: Vec<_> = self
                .selected_ids()
                .iter()
                .filter_map(|id| self.scene.world_transform(*id))
                .map(|m| m.transform_point3(Vec3::ZERO))
                .collect();
            return (!centers.is_empty())
                .then(|| centers.iter().sum::<Vec3>() / centers.len() as f32);
        }
        let object = self.selected_object()?;
        let vertices = self.component_vertices();
        if vertices.is_empty() {
            return None;
        }
        Some(
            vertices
                .iter()
                .map(|i| {
                    object
                        .world_transform
                        .transform_point3(object.mesh.positions[*i as usize])
                })
                .sum::<Vec3>()
                / vertices.len() as f32,
        )
    }

    pub fn selected_object(&self) -> Option<MeshInstance<'_>> {
        // Edit mode works on the cage (the base mesh before modifiers).
        let id = self.selected?;
        if self.edit_mode.is_component()
            && crate::edit_tools::cage::has_viewport_modifiers(&self.scene, id)
        {
            return self.scene.cage_instance(id);
        }
        self.scene.mesh_instance(id)
    }

    fn request(&self) -> Request {
        let mut settings = self.settings.clone();
        settings.max_samples = self.requested_samples(settings.max_samples);
        (settings.width, settings.height) = self.pacing.size(settings.width, settings.height);
        Request {
            scene: self.scene_snapshot.clone(),
            camera: self.scene.camera,
            world: self.scene.world.clone(),
            settings,
            generation: self.generation,
            live: self.sculpt_live(),
        }
    }

    /// Ask the worker again for the same film, with the current sample
    /// target: Pause holds it, Resume continues it. No new generation.
    pub(crate) fn request_more_samples(&mut self) {
        if !self.needs_render {
            self.worker.request(self.request());
        }
    }

    pub(crate) fn invalidate(&mut self, geometry: bool, cx: &mut Context<Self>) {
        self.update_viewport_dimensions();
        let moving = self.pacing.change(
            crate::platform::Instant::now(),
            self.view_held(),
            self.settings.mode,
            u64::from(self.settings.width) * u64::from(self.settings.height),
        );
        if moving && self.pacing.begin_settling() {
            self.settle_when_rested(cx);
        }
        self.restart_render(geometry, cx);
    }

    /// Whether a drag that changes the view on every move is under way.
    pub(crate) fn view_held(&self) -> bool {
        self.navigation.is_some()
            || self.transform_drag.is_some()
            || self.cad_tool.feature.drag.is_some()
            || self.cad_tool.is_dragging()
            || self.panels.is_scrubbing()
    }

    /// Draws the view at full size once it has stopped changing.
    fn settle_when_rested(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut left = crate::frame_pacing::SETTLE;
            loop {
                cx.background_executor().timer(left).await;
                let next = this.update(cx, |studio, cx| {
                    let reduced = studio.pacing.reduced();
                    let next = {
                        let held = studio.view_held();
                        studio.pacing.settle(crate::platform::Instant::now(), held)
                    };
                    if next.is_none() {
                        // A drag that rests is worth an exact result.
                        if studio.cad.held {
                            studio.sync_parts();
                        }
                        if reduced {
                            studio.restart_render(false, cx);
                        } else {
                            // Frames taken while painting did not redraw the
                            // panels that report on them.
                            cx.notify();
                        }
                    }
                    next
                });
                match next {
                    Ok(Some(more)) => left = more,
                    _ => break,
                }
            }
        })
        .detach();
    }

    /// Starts a new generation: the view changed, or its size should.
    fn restart_render(&mut self, geometry: bool, cx: &mut Context<Self>) {
        if geometry {
            self.scene_revision += 1;
            self.needs_snapshot = true;
            self.surface_query.take();
            self.measurement_cache.get_mut().take();
            self.local_dimension_cache.get_mut().take();
            // Edits, undo and loads can leave part tessellations stale.
            self.sync_parts();
            self.follow_sculpted_object();
        }
        if geometry || cfg!(target_family = "wasm") {
            self.request_faces();
        }
        self.generation += 1;
        self.pacing.rendering(self.settings.mode, self.generation);
        self.denoised_generation = None;
        self.denoise_error = None;
        // Sculpting shows the surface itself, without a selection outline.
        self.settings.selected = self.selected.filter(|_| !self.is_sculpting());
        self.settings.edit_wireframe = self.edit_mode.is_component() && !self.cage_overlay_active();
        self.settings.edit_vertices = self.edit_mode == EditMode::Vertex;
        // The UV editor's checker also shows on the mesh in Material Preview.
        self.settings.uv_checker = self.uv_editor_visible() && self.model.uv.checker;
        self.samples = 0;
        self.render_progress.restart();
        if !self.needs_render {
            self.needs_render = true;
            let entity = cx.weak_entity();
            // Flush after this input/effect cycle, with no timer delay. Multiple
            // edits in one cycle share a single expensive geometry snapshot.
            cx.defer(move |cx| {
                let _ = entity.update(cx, |studio, _| studio.submit_render());
            });
        }
        cx.notify();
    }

    /// A material, light or render setting changed. The renderer needs the
    /// scene again, but no surface moved: picking and measurements keep what
    /// they worked out, which takes a dense mesh longer than a frame.
    pub(crate) fn invalidate_look(&mut self, cx: &mut Context<Self>) {
        self.scene_revision += 1;
        self.needs_snapshot = true;
        self.invalidate(false, cx);
    }

    pub(crate) fn visibility_query(&self) -> &supersolid_core::SurfaceQuery {
        // Camera moves, selection changes and completed GPU frames all repaint
        // overlays. Their world-space geometry is unchanged; rebuild lazily only
        // after a scene edit, through the renderer's existing invalidation path.
        self.surface_query
            .get_or_init(|| supersolid_core::SurfaceQuery::new(&self.scene))
    }

    fn submit_render(&mut self) {
        if let Some(since) = self.startup_hold {
            if self.cad_idle() || since.elapsed() >= STARTUP_HOLD {
                self.startup_hold = None;
            } else {
                // Regeneration finishing (or the hold timing out) renders.
                self.needs_render = false;
                return;
            }
        }
        if self.needs_snapshot {
            // The document, plus what kernel results will change.
            self.scene_snapshot = Arc::new(self.snapshot());
            self.needs_snapshot = false;
        }
        self.worker.request(self.request());
        self.needs_render = false;
    }

    /// Shows `presented` from now on.
    fn accept_frame(
        &mut self,
        (generation, frame, image): crate::render_worker::PresentedFrame,
        cx: &mut Context<Self>,
    ) {
        // Display the latest completed work while input advances. Requiring an
        // exact generation here would starve presentation throughout a drag.
        self.samples = if generation == self.generation {
            frame.samples
        } else {
            0
        };
        self.note_shader_error(frame.shader_error.clone());
        self.render_ms = frame.elapsed_ms;
        if let Some(mode) = self.pacing.mode_of(generation) {
            self.pacing.measured(
                mode,
                u64::from(frame.width()) * u64::from(frame.height()),
                frame.gpu_ms.unwrap_or(frame.elapsed_ms),
            );
        }
        self.render_error = None;
        // Retain the clean image as the raw estimator keeps refining.
        // Switching back to raw between denoising updates causes flicker.
        if self.denoised_generation == Some(self.generation) {
            return;
        }
        self.frame = Some(frame);
        self.frame_generation = generation;
        // Frames presented in place keep one image per film; it
        // stays in GPUI's atlas until the film changes.
        if let Some(previous) = std::mem::replace(&mut self.frame_image, image)
            && !self
                .frame_image
                .as_ref()
                .is_some_and(|image| Arc::ptr_eq(image, &previous))
        {
            // Deferred: this also runs while the window is being drawn.
            cx.defer(move |cx| cx.drop_image(previous, None));
        }
    }

    /// Brings `frame` up to date while the window is drawn, waiting a little
    /// for one that is nearly finished (see [`crate::frame_pacing`]), so that
    /// geometry and overlays move on the same refresh as the input.
    pub(crate) fn catch_up_frame(&mut self, cx: &mut Context<Self>) {
        if self.frame.is_none() || self.frame_generation >= self.generation {
            return;
        }
        let started = crate::platform::Instant::now();
        let deadline = self.draw_started + crate::frame_pacing::FRAME_WAIT;
        let presented = self.worker.wait_frame(self.frame_generation, deadline);
        self.pacing.waited = started.elapsed();
        if let Some(presented) = presented {
            self.accept_frame(presented, cx);
            self.observe_render_progress();
        }
    }

    fn receive_output(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        {
            let mut output = self.worker.take_output();
            if let Some(name) = output.device.take() {
                self.device_name = name;
                changed = true;
            }
            if let Some(presented) = output.frame.take() {
                self.accept_frame(presented, cx);
                changed = true;
            }
            if let Some((generation, frame, image)) = output.denoised.take()
                && generation == self.generation
                && self.settings.mode.progressive()
                && self.settings.denoise.viewport
            {
                self.denoised_generation = Some(generation);
                self.denoise_error = None;
                self.samples = self.samples.max(frame.samples);
                self.frame = Some(frame);
                self.frame_generation = generation;
                if let Some(previous) = self.frame_image.replace(image) {
                    cx.drop_image(previous, None);
                }
                changed = true;
            }
            if let Some((generation, error)) = output.denoise_error.take()
                && generation == self.generation
                && self.settings.denoise.viewport
            {
                self.denoise_error = Some(error);
                changed = true;
            }
            if let Some((generation, error)) = output.render_error.take()
                && (generation == self.generation || (generation == 0 && self.frame.is_none()))
            {
                self.render_error = Some(error.clone());
                self.status = error;
                changed = true;
            }
            while let Some(message) = output.messages.pop_front() {
                match message {
                    Ok(message) => self.status = message,
                    Err(error) => {
                        self.status = error.clone();
                        self.render_error = Some(error);
                    }
                }
                changed = true;
            }
            if output.export_finished {
                self.exporting = false;
                changed = true;
            }
        }
        self.observe_render_progress();
        if changed {
            cx.notify();
        }
    }

    /// The renderer repeats a shader's error with every frame. Saying it each
    /// time would wipe every other message, so only news reaches the status.
    fn note_shader_error(&mut self, error: Option<String>) {
        if error == self.last_shader_error {
            return;
        }
        if let Some(error) = &error {
            self.status = error.clone();
        }
        self.last_shader_error = error;
    }

    /// Called after viewport layout and when a window changes its backing scale.
    pub(crate) fn resize_viewport(&mut self, cx: &mut Context<Self>) {
        if self.update_viewport_dimensions() {
            self.invalidate(false, cx);
        }
    }

    fn update_viewport_dimensions(&mut self) -> bool {
        let bounds = self.bounds.get();
        let (width, height) = crate::viewport::render_dimensions(
            bounds.size,
            self.viewport_scale,
            self.settings.mode,
        );
        if width > 32
            && height > 32
            && (width != self.settings.width || height != self.settings.height)
        {
            self.settings.width = width;
            self.settings.height = height;
            return true;
        }
        false
    }

    pub fn execute(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        if self.updates.restart_pending {
            return;
        }
        if matches!(
            command,
            Command::CheckForUpdates
                | Command::ToggleUpdates
                | Command::DownloadUpdate
                | Command::RestartUpdate
                | Command::SkipUpdate
                | Command::ToggleUpdateChecks
                | Command::ToggleUpdateDownloads
        ) {
            self.overlay_return = None;
            self.execute_update(command, window, cx);
            return;
        }
        if self.updates.open {
            return;
        }
        // Undo steps, saved files and renders hold code that matches its graph.
        self.sync_graph_now(cx);
        if let Command::Dock(command) = command {
            // The dock's tabs take the keyboard, so nothing may stay open
            // that looks as if it were still being typed into.
            self.close_field(cx);
            self.overlay_return = None;
            self.stl_dialog = None;
            self.theme_picker = None;
            self.palette_open = false;
            self.help_open = false;
            self.panels.close_menu();
            self.execute_dock(command, window, cx);
            return;
        }
        if let Some(editor) = &self.shader_editor
            && matches!(command, Command::Undo | Command::Redo)
            && editor.read(cx).focus.is_focused(window)
        {
            editor.update(cx, |editor, cx| editor.undo(command == Command::Redo, cx));
            return;
        }
        // An overlay borrows the keyboard and gives it back when it closes;
        // one that opens from another takes that over. Saving leaves the
        // keyboard where it was before the overlay, and any other command
        // leaves it with the viewport. With no overlay open, what an earlier
        // one borrowed no longer counts: its owner may be hidden by now.
        let saves = matches!(command, Command::Save | Command::SaveAs);
        let borrows = matches!(
            command,
            Command::TogglePalette | Command::ToggleTheme | Command::ToggleHelp
        );
        if borrows
            && let Some(focused) = window.focused(cx).filter(|focused| *focused != self.focus)
        {
            self.overlay_return = Some(focused);
        } else if !(self.overlay_open() && (borrows || saves)) {
            self.overlay_return = None;
        }
        // Undo from the node canvas keeps the canvas focused.
        if !(saves
            || matches!(command, Command::Undo | Command::Redo)
                && self.material_editor.nodes.focus.is_focused(window))
        {
            window.focus(&self.focus, cx);
        }
        self.stl_dialog = None;
        self.shading_pie = None;
        self.panels.close_menu();
        if command != Command::ToggleTheme {
            self.theme_picker = None;
        }
        if !matches!(
            command,
            Command::TogglePreviewSettings
                | Command::SetPreviewStudio(_)
                | Command::TogglePreviewWorld
                | Command::TogglePreviewAo
                | Command::LoadPreviewHdri
                | Command::ResetPreview
        ) {
            self.preview_open = false;
        }
        if self.transform_drag.is_some() {
            self.finish_transform(false, cx);
            if self.transform_drag.is_some() {
                return;
            }
        }
        if self.uv_drag_before_command(command, cx) {
            return;
        }
        self.box_select = None;
        if let Some((field, text)) = &self.active_field {
            let typed = *text != self.field_edit_text(*field);
            match command {
                // Undo takes back what is being typed before any edit.
                Command::Undo | Command::Redo if typed => {
                    self.active_field = None;
                    self.status = "Value edit cancelled".into();
                    cx.notify();
                    return;
                }
                Command::Model(crate::edit_tools::ModelCommand::ToolCancel) => {
                    self.active_field = None;
                }
                // Not without the value being typed for it.
                Command::Model(crate::edit_tools::ModelCommand::ToolDone) if typed => {
                    if !self.settle_field(cx) {
                        return;
                    }
                }
                // These read the document or leave it: the value belongs in
                // it, and one that is wrong is put right first.
                Command::New
                | Command::Open
                | Command::Save
                | Command::SaveAs
                | Command::ExportObj
                | Command::ExportStl
                | Command::ExportGltf
                | Command::ExportImage
                | Command::Cad(crate::cad::CadCommand::ExportStep)
                | Command::TogglePalette
                    if typed =>
                {
                    self.commit_field(cx);
                    if self.active_field.is_some() {
                        return;
                    }
                }
                _ => self.close_field(cx),
            }
        }
        self.run_command(command, window, cx);
        self.return_focus(window, cx);
    }

    fn run_command(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(command, Command::TogglePalette | Command::ToggleHelp) {
            self.palette_open = false;
            self.help_open = false;
        }
        if self.sculpt_before_command(command, cx) {
            cx.notify();
            return;
        }
        if self.draw_before_command(command, cx) {
            cx.notify();
            return;
        }
        if self.cad_tool_before_command(command, window, cx) {
            cx.notify();
            return;
        }
        if self.model_before_command(command, window, cx) {
            cx.notify();
            return;
        }
        if self.cad_blocks(command) {
            cx.notify();
            return;
        }
        self.anim_before_command(command);
        match command {
            Command::CheckForUpdates
            | Command::ToggleUpdates
            | Command::DownloadUpdate
            | Command::RestartUpdate
            | Command::SkipUpdate
            | Command::ToggleUpdateChecks
            | Command::ToggleUpdateDownloads => unreachable!(),
            Command::New | Command::Open if !self.may_replace_project(command, window, cx) => {}
            Command::New => self.new_scene(cx),
            Command::Open => self.choose_open(false, cx),
            Command::ImportObj => self.choose_open(true, cx),
            Command::ImportGltf => self.choose_gltf_import(cx),
            Command::ImportStl | Command::ExportStl => {
                self.navigation = None;
                self.stl_dialog = Some(StlDialog {
                    direction: if command == Command::ImportStl {
                        StlDirection::Import
                    } else {
                        StlDirection::Export
                    },
                    unit: self.stl_unit,
                    selected_only: !self.selected_ids().is_empty(),
                });
            }
            Command::Save => {
                if self.saving {
                    self.save_again();
                } else if let Some(path) = self.path.clone() {
                    self.save_to(path, cx);
                } else {
                    self.choose_save(Command::SaveAs, cx);
                }
            }
            Command::SaveAs | Command::ExportObj | Command::ExportGltf | Command::ExportImage => {
                self.choose_save(command, cx)
            }
            Command::Add(primitive) => {
                self.history.checkpoint(&self.scene);
                let id = self.scene.add(primitive);
                self.select_objects([id].into_iter().collect(), Some(id));
                self.mark_edited();
                self.status = format!("Added {}", primitive.label());
                self.invalidate(true, cx);
            }
            Command::Select(id) => {
                self.select_objects([id].into_iter().collect(), Some(id));
                self.status = self
                    .scene
                    .object(id)
                    .map(|o| format!("Selected {}", o.name))
                    .unwrap_or_default();
                self.invalidate(false, cx);
            }
            Command::ToggleVisible(id) => {
                self.history.checkpoint(&self.scene);
                if let Some(object) = self.scene.object_mut(id) {
                    object.visible = !object.visible;
                }
                self.mark_edited();
                self.invalidate(true, cx);
            }
            Command::Delete if self.edit_mode.is_component() => {
                if let Some(id) = self.selected {
                    let before = self.scene.clone();
                    if !self.component_elements().is_empty() {
                        let elements = self.component_elements();
                        match self
                            .scene
                            .object_mesh_mut(id)
                            .unwrap()
                            .delete_elements(&elements)
                        {
                            Ok(()) => {
                                self.history.checkpoint(&before);
                                self.clear_components();
                                self.mark_edited();
                                self.status = "Component deleted".into();
                                self.invalidate(true, cx);
                            }
                            Err(error) => self.status = error.to_string(),
                        }
                    } else {
                        self.status = "Select a component first".into();
                    }
                }
            }
            Command::Delete => {
                let ids: Vec<u64> = self.selected_ids().into_iter().collect();
                if ids.is_empty() {
                    self.status = self.nothing_to_edit().unwrap_or_default().into();
                } else {
                    self.history.checkpoint(&self.scene);
                    supersolid_core::ops::remove_objects(&mut self.scene, &ids);
                    self.select_objects(Default::default(), None);
                    self.mark_edited();
                    self.status = format!(
                        "{} deleted",
                        crate::ui::format::plural(ids.len(), "object", "objects")
                    );
                    self.invalidate(true, cx);
                }
            }
            Command::Duplicate if self.nothing_to_edit().is_some() => {
                self.status = self.nothing_to_edit().unwrap_or_default().into();
            }
            Command::Duplicate => {
                if let Some(id) = self.selected {
                    let before = self.scene.clone();
                    let selection_before = self.component_elements();
                    let mode_before = self.edit_mode;
                    let objects_before = self.selected_ids();
                    if self.edit_mode.is_component() {
                        let faces = self.selected_faces();
                        if faces.is_empty() {
                            self.status = "Select faces to duplicate a mesh region".into();
                        } else {
                            match self
                                .scene
                                .object_mesh_mut(id)
                                .unwrap()
                                .duplicate_faces(&faces)
                            {
                                Ok(faces) => {
                                    self.edit_mode = EditMode::Face;
                                    self.set_components(
                                        faces
                                            .into_iter()
                                            .map(supersolid_core::MeshElement::Face)
                                            .collect(),
                                    );
                                    self.start_transform(Tool::Move, None, true, cx);
                                }
                                Err(error) => self.status = error.to_string(),
                            }
                        }
                    } else {
                        let mut copies = std::collections::BTreeMap::new();
                        for original in &objects_before {
                            if let Some(copy) = self.scene.duplicate(*original) {
                                self.scene.object_mut(copy).unwrap().transform =
                                    before.object(*original).unwrap().transform;
                                copies.insert(*original, copy);
                            }
                        }
                        for (&original, &copy) in &copies {
                            if let Some(parent) = before
                                .object(original)
                                .and_then(|o| o.parent)
                                .and_then(|p| copies.get(&p))
                                .copied()
                            {
                                self.scene.object_mut(copy).unwrap().parent = Some(parent);
                            }
                        }
                        self.select_objects(
                            copies.values().copied().collect(),
                            copies.get(&id).copied(),
                        );
                        self.start_transform(Tool::Move, None, true, cx);
                    }
                    if let Some(drag) = self.transform_drag.as_mut() {
                        drag.history_before = Some(before);
                        drag.selection_before = selection_before;
                        drag.selection_mode_before = mode_before;
                        drag.selection_object_before = Some(id);
                        drag.objects_before = objects_before;
                        drag.changed = true;
                        self.status = crate::apply_hint!("Duplicate · Move the copy").into();
                        self.invalidate(true, cx);
                    } else if self.scene != before {
                        // Objects without a mesh (sketches) duplicate in place.
                        self.history.checkpoint(&before);
                        self.mark_edited();
                        self.status = "Duplicated".into();
                        self.invalidate(true, cx);
                    }
                }
            }
            Command::Undo | Command::Redo => self.undo_or_redo(command == Command::Redo, cx),
            Command::FrameSelected => {
                if let Some((center, radius)) = self.selection_frame() {
                    let size = self.bounds.get().size;
                    let aspect = f32::from(size.width) / f32::from(size.height).max(1.);
                    self.scene.camera.frame_in_viewport(center, radius, aspect);
                    self.status = "Selection framed".into();
                    self.invalidate(false, cx);
                } else {
                    self.status = "Select an object or face to frame".into();
                }
            }
            Command::FrameAll => {
                let mut minimum = Vec3::splat(f32::INFINITY);
                let mut maximum = Vec3::splat(f32::NEG_INFINITY);
                for instance in self
                    .scene
                    .mesh_instances()
                    .filter(|o| self.scene.is_effectively_visible(o.id))
                {
                    for position in &instance.mesh.positions {
                        let world = instance.world_transform.transform_point3(*position);
                        minimum = minimum.min(world);
                        maximum = maximum.max(world);
                    }
                }
                if minimum.is_finite() && maximum.is_finite() {
                    let size = self.bounds.get().size;
                    let aspect = f32::from(size.width) / f32::from(size.height).max(1.);
                    self.scene.camera.frame_in_viewport(
                        (minimum + maximum) * 0.5,
                        minimum.distance(maximum) * 0.5,
                        aspect,
                    );
                    self.status = "All visible geometry framed".into();
                    self.invalidate(false, cx);
                } else {
                    self.status = "No visible geometry to frame".into();
                }
            }
            Command::ViewFront
            | Command::ViewBack
            | Command::ViewRight
            | Command::ViewLeft
            | Command::ViewTop
            | Command::ViewBottom
            | Command::ViewPerspective => {
                let camera = &mut self.scene.camera;
                match command {
                    Command::ViewFront => {
                        camera.yaw = 0.;
                        camera.pitch = 0.;
                        camera.orthographic = true;
                    }
                    Command::ViewBack => {
                        camera.yaw = std::f32::consts::PI;
                        camera.pitch = 0.;
                        camera.orthographic = true;
                    }
                    Command::ViewLeft => {
                        camera.yaw = -std::f32::consts::FRAC_PI_2;
                        camera.pitch = 0.;
                        camera.orthographic = true;
                    }
                    Command::ViewBottom => {
                        camera.yaw = 0.;
                        camera.pitch = -std::f32::consts::FRAC_PI_2;
                        camera.orthographic = true;
                    }
                    Command::ViewRight => {
                        camera.yaw = std::f32::consts::FRAC_PI_2;
                        camera.pitch = 0.;
                        camera.orthographic = true;
                    }
                    Command::ViewTop => {
                        camera.yaw = 0.;
                        camera.pitch = std::f32::consts::FRAC_PI_2;
                        camera.orthographic = true;
                    }
                    _ => {
                        camera.yaw = 0.65;
                        camera.pitch = 0.36;
                        camera.orthographic = false;
                    }
                }
                self.invalidate(false, cx);
            }
            Command::ToggleProjection => {
                self.scene.camera.orthographic = !self.scene.camera.orthographic;
                self.invalidate(false, cx);
            }
            Command::SetMode(mode) => {
                if self.settings.mode != mode {
                    self.settings.mode = mode;
                    self.invalidate(false, cx);
                }
                self.status = format!("{} viewport", mode.label());
            }
            Command::SetTool(tool) => {
                self.tool = tool;
                self.status = format!("{tool:?} tool · Drag the selected object or an axis handle");
            }
            Command::ToggleEdit | Command::SetEditMode(_) => {
                let previous_mode = if self.edit_mode == EditMode::Object {
                    self.last_edit_mode
                } else {
                    self.edit_mode
                };
                let mut stored = self.components.clone();
                stored.extend(self.selected_face.map(supersolid_core::MeshElement::Face));
                stored.extend(self.selected_edge.map(supersolid_core::MeshElement::Edge));
                stored.extend(
                    self.selected_vertex
                        .map(supersolid_core::MeshElement::Vertex),
                );
                let covered = self.selected_cage().map(|cage| {
                    supersolid_core::MeshSelection::from_elements(&stored)
                        .flush(cage.mesh, previous_mode.select_mode())
                });
                self.edit_mode = match command {
                    Command::SetEditMode(mode) => mode,
                    _ if self.edit_mode.is_component() => EditMode::Object,
                    _ => self.last_edit_mode,
                };
                if self.edit_mode.is_component() {
                    self.last_edit_mode = self.edit_mode;
                }
                if previous_mode.is_component()
                    && self.edit_mode.is_component()
                    && previous_mode != self.edit_mode
                {
                    self.set_mesh_selection(&covered.unwrap_or_default());
                }
                self.box_select = None;
                self.status = format!(
                    "{} mode · Shift-click extend · B box select · G / R / S transform",
                    self.edit_mode.label()
                );
                self.invalidate(false, cx);
            }
            Command::SelectAll
            | Command::DeselectAll
            | Command::InvertSelection
            | Command::SelectLinked => {
                if self.edit_mode.is_component() {
                    let all = self.all_components();
                    let selected = self.component_elements();
                    let elements = match command {
                        Command::SelectAll => all,
                        Command::DeselectAll => Default::default(),
                        Command::InvertSelection => all.difference(&selected).copied().collect(),
                        _ => {
                            let mut vertices: std::collections::BTreeSet<_> =
                                self.component_vertices().into_iter().collect();
                            if let Some(object) = self.selected_object() {
                                loop {
                                    let before = vertices.len();
                                    for face in &object.mesh.faces {
                                        if face.iter().any(|i| vertices.contains(i)) {
                                            vertices.extend(face);
                                        }
                                    }
                                    if vertices.len() == before {
                                        break;
                                    }
                                }
                                all.into_iter()
                                    .filter(|e| {
                                        e.vertex_indices(object.mesh)
                                            .iter()
                                            .all(|i| vertices.contains(i))
                                    })
                                    .collect()
                            } else {
                                Default::default()
                            }
                        }
                    };
                    self.set_components(elements);
                    self.status = self.component_summary();
                    cx.notify();
                } else {
                    let all: std::collections::BTreeSet<_> = self
                        .scene
                        .mesh_instances()
                        .filter(|o| o.selectable && self.scene.is_effectively_visible(o.id))
                        .map(|o| o.id)
                        .collect();
                    let selected = self.selected_ids();
                    let ids = match command {
                        Command::SelectAll => all,
                        Command::DeselectAll => Default::default(),
                        Command::InvertSelection => all.difference(&selected).copied().collect(),
                        _ => selected,
                    };
                    self.select_objects(ids, self.selected);
                    self.status = self.objects_summary();
                    self.invalidate(false, cx);
                }
            }
            Command::BoxSelect => {
                self.box_select = Some(crate::viewport::BoxSelection::default());
                self.status = platform_shortcut(
                    "Box select · Drag to select · Shift add · ⌘ subtract · Esc cancels",
                    "Box select · Drag to select · Shift add · Ctrl subtract · Esc cancels",
                )
                .into();
            }
            Command::Extrude | Command::Inset => {
                self.start_mesh_tool(
                    if command == Command::Extrude {
                        crate::modelling::MeshTool::Extrude
                    } else {
                        crate::modelling::MeshTool::Inset
                    },
                    cx,
                );
            }
            Command::Bevel => self.start_mesh_tool(crate::modelling::MeshTool::Bevel, cx),
            Command::Triangulate | Command::FlipNormals | Command::RecalculateNormals => {
                self.finish_mesh(command, cx);
            }
            Command::ApplyScale | Command::ApplyRotationScale | Command::CenterOrigin => {
                self.apply_object_command(command, cx);
            }
            Command::Subdivide => {
                if let Some(reason) = self.command_unavailable(command) {
                    self.status = reason.into();
                } else if let Some(id) = self
                    .selected
                    .filter(|id| self.scene.object_mesh(*id).is_some())
                {
                    if self.scene.object_mesh(id).unwrap().faces.len() > 100_000 {
                        self.status = "Subdivision limit reached (100k input faces)".into();
                    } else {
                        let before = self.scene.clone();
                        match self.scene.object_mesh_mut(id).unwrap().subdivide_checked() {
                            Ok(()) => {
                                self.history.checkpoint(&before);
                                self.clear_components();
                                self.mark_edited();
                                self.status = "Catmull–Clark subdivision applied".into();
                                self.invalidate(true, cx);
                            }
                            Err(error) => self.status = format!("Subdivision: {error:#}"),
                        }
                    }
                }
            }
            Command::SetDenoiseQuality(quality) if quality == self.settings.denoise.quality => {}
            Command::ToggleViewportDenoise
            | Command::ToggleRenderDenoise
            | Command::ToggleFastDenoise
            | Command::SetDenoiseQuality(_) => {
                self.history.checkpoint(&self.scene);
                match command {
                    Command::ToggleViewportDenoise => {
                        self.settings.denoise.viewport = !self.settings.denoise.viewport
                    }
                    Command::ToggleRenderDenoise => {
                        self.settings.denoise.render = !self.settings.denoise.render
                    }
                    Command::ToggleFastDenoise => {
                        self.settings.denoise.fast_preview = !self.settings.denoise.fast_preview
                    }
                    Command::SetDenoiseQuality(quality) => self.settings.denoise.quality = quality,
                    _ => unreachable!(),
                }
                self.scene.render.denoise = self.settings.denoise;
                self.mark_edited();
                self.status = "Denoising updated".into();
                self.invalidate(false, cx);
            }
            Command::ToggleGrid => {
                self.settings.show_grid = !self.settings.show_grid;
                self.invalidate(false, cx);
            }
            Command::ToggleMeasurements => {
                self.show_measurements = !self.show_measurements;
                self.status = if self.show_measurements {
                    "Measurements on · World dimensions and selected edge lengths"
                } else {
                    "Measurements hidden"
                }
                .into();
            }
            Command::SetShader(ShaderKind::Custom) | Command::EditShader => {
                self.open_code_tab(window, cx)
            }
            Command::SetShader(kind) => {
                self.edit_material(cx, |m| {
                    if kind == ShaderKind::Glass && m.shader != kind {
                        m.base_color = Vec3::ONE;
                        m.specular_roughness = 0.06;
                        m.base_metalness = 0.0;
                        m.set_emission(Vec3::ZERO);
                    }
                    m.shader = kind;
                });
            }
            Command::SetTextureMapping(mapping) => self.edit_material(cx, |m| m.mapping = mapping),
            Command::LoadTexture(slot) => self.choose_texture(slot, cx),
            Command::ClearTexture(slot) => {
                self.texture_request_id += 1;
                self.texture_loading = false;
                self.edit_material(cx, |m| m.textures[slot as usize] = None);
            }
            Command::ApplyShader => {
                self.apply_code(false, cx);
                if let Some(editor) = &self.shader_editor {
                    let focus = editor.read(cx).focus.clone();
                    window.focus(&focus, cx);
                }
            }
            Command::ToggleTheme => {
                self.theme_picker = if self.theme_picker.is_some() {
                    None
                } else {
                    Some(ThemePicker::new(self.theme))
                };
                self.navigation = None;
            }
            Command::CloseShader => self.close_code_tab(window, cx),
            Command::TogglePalette => {
                self.palette_open = !self.palette_open;
                self.palette_exports_only = false;
                self.palette_query.clear();
                self.palette_index = 0;
                self.help_open = false;
            }
            Command::ToggleHelp => {
                self.help_open = !self.help_open;
                self.palette_open = false;
            }
            Command::TogglePreviewSettings => {
                self.preview_open = !self.preview_open;
                self.navigation = None;
                if self.preview_open && self.settings.mode != RenderMode::MaterialPreview {
                    self.settings.mode = RenderMode::MaterialPreview;
                    self.invalidate(false, cx);
                }
            }
            Command::SetPreviewStudio(studio) => {
                self.preview_load_id += 1;
                self.preview_loading = false;
                self.settings.preview.studio = studio;
                self.settings.preview.hdri_path = None;
                self.settings.preview.use_scene_world = false;
                self.status = format!("{} environment", studio.label());
                self.invalidate(false, cx);
            }
            Command::TogglePreviewWorld => {
                self.preview_load_id += 1;
                self.preview_loading = false;
                self.settings.preview.use_scene_world = !self.settings.preview.use_scene_world;
                self.status = if self.settings.preview.use_scene_world {
                    "Preview uses the scene world"
                } else {
                    "Preview uses environment lighting"
                }
                .into();
                self.invalidate(false, cx);
            }
            Command::TogglePreviewAo => {
                self.settings.preview.ambient_occlusion = !self.settings.preview.ambient_occlusion;
                self.invalidate(false, cx);
            }
            Command::ResetPreview => {
                self.preview_load_id += 1;
                self.preview_loading = false;
                self.settings.preview = default_preview();
                self.status = "Preview lighting reset".into();
                self.invalidate(false, cx);
            }
            Command::LoadPreviewHdri => self.choose_preview_hdri(cx),
            Command::Draw(_) => {}
            Command::Cad(command) => self.execute_cad(command, cx),
            Command::CadTool(_) => {}
            Command::Timeline(command) => self.execute_timeline(command, window, cx),
            Command::Anim(command) => self.execute_anim(command, window, cx),
            Command::Prop(command) => self.execute_prop(command, window, cx),
            Command::Model(_) | Command::Sculpt(_) => {}
            Command::Dock(command) => self.execute_dock(command, window, cx),
        }
        cx.notify();
    }

    fn new_scene(&mut self, cx: &mut Context<Self>) {
        self.preview_load_id += 1;
        self.preview_loading = false;
        self.replace_document(crate::startup::studio_scene(), cx);
        self.history = History::default();
        self.selected = crate::startup::hero(&self.scene);
        self.path = None;
        self.project_name = "Untitled".into();
        self.dirty = false;
        self.status = "New studio scene".into();
        self.invalidate(true, cx);
    }

    fn choose_preview_hdri(&mut self, cx: &mut Context<Self>) {
        if self.preview_loading {
            return;
        }
        self.preview_load_id += 1;
        let load_id = self.preview_load_id;
        self.preview_loading = true;
        let receiver = crate::platform::prompt_for_paths(
            cx,
            PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some("Load Radiance HDR environment (.hdr)".into()),
            },
        );
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            let _ = this.update(cx, |s, cx| {
                if s.preview_load_id != load_id {
                    return;
                }
                s.preview_loading = false;
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            s.load_preview_hdri(path, cx);
                        }
                    }
                    Ok(Err(error)) => s.status = format!("File dialog: {error}"),
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn load_preview_hdri(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.preview_load_id += 1;
        let load_id = self.preview_load_id;
        let epoch = self.project_epoch;
        self.preview_loading = true;
        self.status = "Loading HDR environment…".into();
        let source = path.clone();
        let decode = cx
            .background_executor()
            .spawn(async move { supersolid_render::validate_hdri(&source) });
        cx.spawn(async move |this, cx| {
            let result = decode.await;
            let _ = this.update(cx, |s, cx| {
                if s.preview_load_id != load_id {
                    return;
                }
                s.preview_loading = false;
                if s.project_epoch == epoch {
                    match result {
                        Ok(()) => {
                            s.status = format!("HDR environment · {}", file_stem(&path));
                            s.settings.preview.hdri_path = Some(path);
                            s.settings.preview.use_scene_world = false;
                            s.invalidate(false, cx);
                        }
                        Err(error) => s.status = format!("HDR environment: {error:#}"),
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn choose_open(&mut self, import: bool, cx: &mut Context<Self>) {
        if self.loading {
            self.status = "A project open or import is already in progress".into();
            cx.notify();
            return;
        }
        let epoch = self.project_epoch;
        let edits = self.edits;
        let receiver = crate::platform::prompt_for_paths(
            cx,
            PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some(
                    if import {
                        "Import Wavefront OBJ"
                    } else {
                        "Open Supersolid project"
                    }
                    .into(),
                ),
            },
        );
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            let _ = this.update(cx, |s, cx| {
                match result {
                    Ok(Ok(Some(paths))) => {
                        let what = if import { "Import" } else { "Open" };
                        if let Some(path) = paths.first()
                            && s.accepts_choice(epoch, what)
                        {
                            // The user agreed to lose what there was when
                            // the dialog opened, not what came after.
                            s.close_field(cx);
                            if import || s.edits == edits {
                                s.open_from(path.clone(), import, cx);
                            } else {
                                s.status = OPEN_SKIPPED.into();
                            }
                        }
                    }
                    Ok(Err(error)) => s.status = format!("File dialog: {error}"),
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn choose_gltf_import(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            self.status = "A project open or import is already in progress".into();
            cx.notify();
            return;
        }
        let epoch = self.project_epoch;
        let receiver = crate::platform::prompt_for_paths(
            cx,
            PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some("Import glTF".into()),
            },
        );
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            let _ = this.update(cx, |s, cx| {
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.first()
                            && s.accepts_choice(epoch, "Import")
                        {
                            s.open_gltf_from(path.clone(), cx);
                        }
                    }
                    Ok(Err(error)) => s.status = format!("File dialog: {error}"),
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn open_gltf_from(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.open_document(path, Some(MeshImport::Gltf), cx);
    }

    /// Open the file Supersolid was launched with: another program's model
    /// is imported into the startup scene.
    pub(crate) fn open_at_launch(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let extension = extension_of(&path);
        if is_import(&extension) {
            self.import_path(path, &extension, cx);
        } else {
            self.open_from(path, false, cx);
        }
    }

    fn import_path(&mut self, path: PathBuf, extension: &str, cx: &mut Context<Self>) {
        match extension {
            "gltf" | "glb" => self.open_gltf_from(path, cx),
            "obj" => self.open_from(path, true, cx),
            "stl" => self.open_stl_from(path, self.stl_unit, cx),
            _ => self.import_step_from(path, cx),
        }
    }

    /// Open or import a file dropped on the window, by its extension.
    pub(crate) fn open_dropped(&mut self, paths: &ExternalPaths, cx: &mut Context<Self>) {
        let Some(path) = paths.paths().first().cloned() else {
            return;
        };
        let extension = extension_of(&path);
        match extension.as_str() {
            _ if is_import(&extension) => self.import_path(path, &extension, cx),
            project if update_flow::is_project_extension(project) => {
                self.open_dropped_project(path, cx)
            }
            _ => {
                self.status =
                    "Drop a .supersolid project or a .gltf, .glb, .obj, .stl or .step file".into();
                cx.notify();
            }
        }
    }

    pub(crate) fn open_from(&mut self, path: PathBuf, import: bool, cx: &mut Context<Self>) {
        self.open_document(path, import.then_some(MeshImport::Obj), cx);
    }

    pub(crate) fn open_stl_from(&mut self, path: PathBuf, unit: StlUnit, cx: &mut Context<Self>) {
        self.open_document(path, Some(MeshImport::Stl(unit)), cx);
    }

    fn open_document(&mut self, path: PathBuf, format: Option<MeshImport>, cx: &mut Context<Self>) {
        if self.loading {
            self.status = "A project open or import is already in progress".into();
            cx.notify();
            return;
        }
        self.loading = true;
        // A dropped file gets here without a command.
        self.stop_playback();
        let import = format.is_some();
        self.status = match format {
            Some(MeshImport::Obj) => "Importing OBJ…",
            Some(MeshImport::Stl(_)) => "Importing STL…",
            Some(MeshImport::Gltf) => "Importing glTF…",
            None => "Opening project…",
        }
        .into();
        let epoch = self.project_epoch;
        let edits = self.edits;
        // The worker owns its candidate. Neither parsing failures nor rejected
        // completions can mutate the live document or its undo history.
        let snapshot = import.then(|| self.scene.clone());
        let base = document::ImportBase::of(&self.scene);
        let source = path.clone();
        let read = move || {
            if let Some(mut scene) = snapshot {
                // What to select, what to frame, and what the import skipped.
                let (selected, framed, notes) = match format.unwrap() {
                    MeshImport::Obj => {
                        let (id, notes) = scene.import_obj_with_notes(&source)?;
                        (vec![id], vec![id], notes)
                    }
                    MeshImport::Stl(unit) => {
                        let (id, notes) = scene.import_stl_with_notes(&source, unit.metres())?;
                        (vec![id], vec![id], notes)
                    }
                    MeshImport::Gltf => {
                        let report = scene.import_gltf(&source)?;
                        (report.roots, report.objects, report.notes)
                    }
                };
                if let Some((center, radius)) = scene.bounds_of(&framed) {
                    scene.camera.frame(center, radius);
                }
                Ok::<_, anyhow::Error>((scene, Some(selected), notes))
            } else {
                Scene::load_with_notes(&source).map(|(scene, notes)| (scene, None, notes))
            }
        };
        let load = cx.background_executor().spawn(async move {
            let loaded = read();
            // The first pick or overlay would build these on the UI thread.
            if let Ok((scene, ..)) = &loaded {
                for instance in scene.mesh_instances() {
                    instance.shared.tree();
                }
            }
            loaded
        });
        cx.spawn(async move |this, cx| {
            let result = load.await;
            // A drag or a tool ends by going back to, or recording, the whole
            // scene it began with, which would drop an import landing now.
            while import
                && this
                    .update(cx, |s, _| {
                        s.project_epoch == epoch && s.holds_earlier_scene()
                    })
                    .unwrap_or(false)
            {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(50))
                    .await;
            }
            let _ = this.update(cx, |s, cx| {
                s.loading = false;
                if !s.accepts_choice(epoch, if import { "Import" } else { "Open" }) {
                    cx.notify();
                    return;
                }
                match result {
                    Ok((scene, Some(ids), notes)) => {
                        s.status = match s.land_import(&base, scene, ids, cx) {
                            Some(Ok(())) => {
                                with_notes(format!("Imported {}", shown_path(&path)), &notes)
                            }
                            Some(Err(error)) => format!("Import failed: {error:#}"),
                            None => return s.open_document(path, format, cx),
                        };
                    }
                    Ok((scene, None, notes)) => {
                        // What was typed or dragged meanwhile is an edit too.
                        s.close_field(cx);
                        if s.edits != edits || s.holds_earlier_scene() {
                            s.status = OPEN_SKIPPED.into();
                            cx.notify();
                            return;
                        }
                        s.replace_document(scene, cx);
                        s.history = History::default();
                        s.selected = s.scene.objects.first().map(|o| o.id);
                        s.path = Some(path.clone());
                        s.project_name = file_stem(&path);
                        s.dirty = false;
                        s.status = with_notes("Project opened".into(), &notes);
                        s.invalidate(true, cx);
                    }
                    Err(error) => {
                        s.status = format!(
                            "{} failed: {error:#}",
                            if import { "Import" } else { "Open" }
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn choose_save(&mut self, kind: Command, cx: &mut Context<Self>) {
        if kind == Command::ExportImage && self.exporting {
            self.status = "An image export is already running".into();
            return;
        }
        if kind == Command::ExportObj && self.exporting_obj {
            self.status = "An OBJ export is already running".into();
            return;
        }
        if kind == Command::ExportGltf && self.exporting_gltf {
            self.status = "A glTF export is already running".into();
            return;
        }
        let epoch = self.project_epoch;
        let output = &self.scene.render.output;
        let extension = match kind {
            Command::ExportObj => "obj",
            Command::ExportGltf => "glb",
            Command::ExportImage if cfg!(not(target_family = "wasm")) => output.format.extension(),
            Command::ExportImage => "png",
            _ => update_flow::PROJECT_EXTENSION,
        };
        // Images start from the Render tab's output: its file name, and its
        // folder when that folder exists.
        let name = match kind {
            Command::ExportImage => format!("{}.{}", output.file_name.trim(), extension),
            _ => format!("{}.{}", self.project_name, extension),
        };
        let output_folder = (kind == Command::ExportImage)
            .then(|| output.path(self.path.as_deref()))
            .and_then(|path| path.parent().map(std::path::Path::to_path_buf))
            .filter(|folder| folder.is_absolute() && folder.is_dir());
        let directory = output_folder
            .or_else(|| {
                self.path
                    .as_ref()
                    .and_then(|p| p.parent())
                    .map(|p| p.to_path_buf())
            })
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("."));
        let window = self.window_handle;
        let receiver = crate::platform::prompt_for_new_path(cx, &directory, Some(&name));
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            let result = document::confirm_path(result, extension, window, cx).await;
            let _ = this.update(cx, |s, cx| {
                match result {
                    Ok(Some(path)) => {
                        let what = match kind {
                            Command::SaveAs => "Save",
                            _ => "Export",
                        };
                        if s.accepts_choice(epoch, what) {
                            // The window stayed live behind the dialog.
                            s.settle_live_edits(cx);
                            match kind {
                                Command::ExportObj => s.export_obj_to(path, cx),
                                Command::ExportGltf => s.export_gltf_to(path, cx),
                                Command::ExportImage => s.export_image_to(path, cx),
                                _ => s.save_to(path, cx),
                            }
                        }
                    }
                    Ok(None) => {}
                    Err(error) => s.status = format!("File dialog: {error}"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn export_obj_to(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.exporting_obj {
            self.status = "An OBJ export is already running".into();
            cx.notify();
            return;
        }
        self.exporting_obj = true;
        self.status = "Exporting OBJ…".into();
        let scene = self.scene.clone();
        let epoch = self.project_epoch;
        let destination = path.clone();
        let export = cx
            .background_executor()
            .spawn(async move { scene.export_obj(&destination) });
        cx.spawn(async move |this, cx| {
            let result = export.await;
            let _ = this.update(cx, |s, cx| {
                s.exporting_obj = false;
                if s.project_epoch != epoch && result.is_ok() {
                    return;
                }
                s.status = match result {
                    Ok(()) => format!("OBJ exported · {}", shown_path(&path)),
                    Err(error) => format!("OBJ export failed: {error:#}"),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Write the visible scene as glTF: `.gltf` JSON for that extension,
    /// binary `.glb` otherwise.
    pub(crate) fn export_gltf_to(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.exporting_gltf {
            self.status = "A glTF export is already running".into();
            cx.notify();
            return;
        }
        self.exporting_gltf = true;
        self.status = "Exporting glTF…".into();
        let scene = self.scene.clone();
        let epoch = self.project_epoch;
        let destination = path.clone();
        let options = supersolid_core::GltfExportOptions::for_file_name(&path.to_string_lossy());
        let export = cx
            .background_executor()
            .spawn(async move { scene.export_gltf(&destination, &options) });
        cx.spawn(async move |this, cx| {
            let result = export.await;
            let _ = this.update(cx, |s, cx| {
                s.exporting_gltf = false;
                if s.project_epoch != epoch && result.is_ok() {
                    return;
                }
                s.status = match result {
                    Ok(export) => with_notes(
                        format!("glTF exported · {}", shown_path(&path)),
                        &export.notes,
                    ),
                    Err(error) => format!("glTF export failed: {error:#}"),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn confirm_stl_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(options) = self.stl_dialog else {
            return;
        };
        if (options.direction == StlDirection::Import && self.loading)
            || (options.direction == StlDirection::Export && self.exporting_stl)
        {
            self.status = "A file operation is already running · Try again when it finishes".into();
            cx.notify();
            return;
        }
        let selection = options.selected_only.then(|| self.selected_ids());
        if options.direction == StlDirection::Export
            && !self.scene.mesh_instances().any(|mesh| {
                self.scene.is_effectively_visible(mesh.id)
                    && selection.as_ref().is_none_or(|ids| ids.contains(&mesh.id))
            })
        {
            self.status = "Nothing visible in the export scope".into();
            cx.notify();
            return;
        }
        self.stl_dialog = None;
        self.stl_unit = options.unit;
        let epoch = self.project_epoch;
        if options.direction == StlDirection::Import {
            let receiver = crate::platform::prompt_for_paths(
                cx,
                PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some("Import STL".into()),
                },
            );
            cx.spawn(async move |this, cx| {
                let result = receiver.await;
                let _ = this.update(cx, |s, cx| {
                    match result {
                        Ok(Ok(Some(paths))) => {
                            if let Some(path) = paths.first()
                                && s.accepts_choice(epoch, "Import")
                            {
                                s.open_stl_from(path.clone(), options.unit, cx);
                            }
                        }
                        Ok(Err(error)) => s.status = format!("File dialog: {error}"),
                        _ => {}
                    }
                    cx.notify();
                });
            })
            .detach();
        } else {
            let name = format!("{}.stl", self.project_name);
            let directory = self
                .path
                .as_ref()
                .and_then(|path| path.parent())
                .map(|path| path.to_path_buf())
                .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
                .unwrap_or_else(|| PathBuf::from("."));
            let receiver = crate::platform::prompt_for_new_path(cx, &directory, Some(&name));
            let window = self.window_handle;
            cx.spawn(async move |this, cx| {
                let result = receiver.await;
                let result = document::confirm_path(result, "stl", window, cx).await;
                let _ = this.update(cx, |s, cx| {
                    match result {
                        Ok(Some(path)) => {
                            if s.accepts_choice(epoch, "Export") {
                                s.settle_live_edits(cx);
                                s.export_stl_to(path, options.unit, selection, cx);
                            }
                        }
                        Ok(None) => {}
                        Err(error) => s.status = format!("File dialog: {error}"),
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    pub(crate) fn export_stl_to(
        &mut self,
        path: PathBuf,
        unit: StlUnit,
        selection: Option<BTreeSet<u64>>,
        cx: &mut Context<Self>,
    ) {
        if self.exporting_stl {
            self.status = "An STL export is already running".into();
            cx.notify();
            return;
        }
        self.exporting_stl = true;
        self.status = "Exporting STL…".into();
        let scene = self.scene.clone();
        let epoch = self.project_epoch;
        let destination = path.clone();
        let export = cx.background_executor().spawn(async move {
            scene.export_stl(&destination, unit.metres(), selection.as_ref())
        });
        cx.spawn(async move |this, cx| {
            let result = export.await;
            let _ = this.update(cx, |s, cx| {
                s.exporting_stl = false;
                // Export owns a snapshot, so editing need not discard its completion.
                if s.project_epoch != epoch && result.is_ok() {
                    return;
                }
                s.status = match result {
                    Ok(()) => format!("STL exported · {} · {}", unit.label(), shown_path(&path)),
                    Err(error) => format!("STL export failed: {error:#}"),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Save the viewport as an image, in its current mode and size. The
    /// path's extension and the Render tab's output pick the format.
    pub(crate) fn export_image_to(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.export_image(path, false, cx);
    }

    /// Render image: Rendered at the output size and the full sample count,
    /// whatever the viewport shows, saved in the output format. The folder
    /// is created when missing.
    pub(crate) fn render_image_to(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        #[cfg(not(target_family = "wasm"))]
        if let Some(folder) = path.parent().filter(|p| !p.as_os_str().is_empty())
            && let Err(error) = std::fs::create_dir_all(folder)
        {
            self.status = format!("Could not create {}: {error}", folder.display());
            cx.notify();
            return;
        }
        self.export_image(path, true, cx);
    }

    fn export_image(&mut self, path: PathBuf, final_render: bool, cx: &mut Context<Self>) {
        if self.exporting {
            self.status = "An image export is already running".into();
            cx.notify();
            return;
        }
        // An image shows the document, not what a tool or a drag previews.
        let mut scene = self.scene.clone();
        self.sculpt_render_scene(&mut scene);
        let mut request = self.request();
        request.scene = Arc::new(Snapshot::new(scene));
        let render = &self.scene.render;
        // The full viewport, also while a moving view is drawn smaller.
        let settings = &mut request.settings;
        settings.width = self.settings.width;
        settings.height = self.settings.height;
        if final_render {
            settings.mode = RenderMode::Rendered;
            settings.width = render.output_width;
            settings.height = render.output_height;
            settings.max_samples = render.max_samples;
        }
        let settings = &request.settings;
        self.status = if settings.mode.progressive() {
            format!(
                "Rendering image · {} × {} px · up to {} · You can keep editing",
                settings.width,
                settings.height,
                crate::ui::format::plural(settings.max_samples as usize, "sample", "samples")
            )
        } else {
            format!("Exporting {} image…", settings.mode.label())
        };
        let (format, quality) = crate::ui::render_tab::image_encoding(&render.output, &path);
        self.exporting = true;
        self.worker.export(request, path, format, quality);
        cx.notify();
    }

    pub(crate) fn save_to(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.saving {
            // The running save may miss the newest edit, or write another
            // file: this one follows it.
            self.save_next.push_back(document::NextSave::To(path));
            cx.notify();
            return;
        }
        // A graph edit makes its shader code a moment later. The file must
        // not hold the new graph with the old code.
        self.sync_graph_now(cx);
        self.saving = true;
        self.status = "Saving project…".into();
        let scene = self.scene.clone();
        let edits = self.edits;
        let epoch = self.project_epoch;
        let window = self.window_handle;
        let destination = path.clone();
        let restart_after_save = self.updates.restart_pending;
        let save = cx
            .background_executor()
            .spawn(async move { scene.save(&destination) });
        cx.spawn(async move |this, cx| {
            let result = save.await;
            let next = this.update(cx, |s, cx| {
                s.saving = false;
                let waiting = s.after_save.take();
                if s.project_epoch != epoch {
                    if restart_after_save {
                        s.updates.restart_pending = false;
                    }
                    // Any save that waits is for the project open now.
                    let current = s.path.clone();
                    s.run_next_save(current, cx);
                    return None;
                }
                let saved = result.is_ok();
                match result {
                    Ok(()) => {
                        s.project_name = file_stem(&path);
                        s.path = Some(path.clone());
                        if s.edits != edits {
                            s.status = "Project saved · Newer changes remain unsaved".into();
                        } else {
                            s.dirty = false;
                            s.status = if s.has_unapplied_code(cx) {
                                "Project saved · Without the shader code that is not applied"
                            } else {
                                "Project saved"
                            }
                            .into();
                        }
                    }
                    Err(error) => s.status = format!("Save failed: {error:#}"),
                }
                cx.notify();
                if restart_after_save {
                    s.finish_update_save(saved, (epoch, edits), cx);
                    return None;
                }
                if s.run_next_save(Some(path), cx) {
                    s.after_save = waiting;
                    return None;
                }
                waiting.filter(|_| saved)
            });
            if let Ok(Some(action)) = next {
                let _ = window.update(cx, |_, window, cx| {
                    this.update(cx, |s, cx| s.resume_after_save(action, window, cx))
                });
            }
        })
        .detach();
        cx.notify();
    }

    pub fn field_value(&self, field: Field) -> String {
        if let Some((active, text)) = &self.active_field
            && *active == field
        {
            return text.clone();
        }
        if field == Field::Name {
            return self
                .selected
                .and_then(|id| self.scene.object(id))
                .map(|o| o.name.clone())
                .unwrap_or_default();
        }
        if let Field::Feature(crate::timeline::FeatureField::Name) = field {
            return self
                .feature_field_text(crate::timeline::FeatureField::Name)
                .unwrap_or_default();
        }
        if let Field::Prop(prop) = field
            && let Some(text) = prop.text(self)
        {
            return text;
        }
        if let Field::Model(model) = field {
            return self.model_field_text(model).unwrap_or_else(|| "—".into());
        }
        if let Field::Sculpt(sculpt) = field {
            return self.sculpt_field_text(sculpt).unwrap_or_else(|| "—".into());
        }
        self.field_numeric_value(field)
            .map(|value| match field {
                Field::Translation(_)
                | Field::Rotation(_)
                | Field::Scale(_)
                | Field::Dimensions(_)
                | Field::CadAdjust(_)
                | Field::Feature(_)
                // Whole degrees and percentages read better without "0.00".
                | Field::PreviewRotation
                | Field::PreviewOpacity
                | Field::PreviewBlur => crate::transform::format_precision_value(value),
                Field::Samples | Field::Bounces | Field::DenoiseStart => value.to_string(),
                Field::Prop(prop) => prop.format(value),
                _ => format!("{value:.2}"),
            })
            .unwrap_or_else(|| "—".into())
    }

    // Shared by compact display and exact edit text; dimensions retain their
    // geometry-invalidated cache rather than scanning vertices per axis.
    pub(crate) fn field_numeric_value(&self, field: Field) -> Option<f32> {
        // Only for the fields that use it: it looks up the evaluated mesh.
        let object = || self.selected_object();
        // The slot these fields write, which need not be the first one.
        let material = || self.active_material();
        match field {
            Field::Name => None,
            Field::Color(axis) => material().map(|m| linear_to_srgb(m.base_color[axis])),
            // Location and rotation apply to every object kind, lights too.
            Field::Translation(axis) => self
                .selected
                .and_then(|id| self.scene.object(id))
                .map(|o| o.transform.translation[axis]),
            Field::Rotation(axis) => self
                .selected
                .and_then(|id| self.scene.object(id))
                .map(|o| o.transform.rotation[axis].to_degrees()),
            Field::Scale(axis) => object().map(|o| o.transform.scale[axis]),
            Field::Dimensions(axis) => object().and_then(|object| {
                let mut cached = self.local_dimension_cache.borrow_mut();
                if cached.as_ref().is_none_or(|(id, _)| *id != object.id) {
                    *cached = Some((
                        object.id,
                        crate::transform::local_dimensions(
                            &object.mesh.positions,
                            object.transform.scale,
                        ),
                    ));
                }
                cached
                    .as_ref()
                    .and_then(|(_, dimensions)| dimensions.map(|size| size[axis]))
            }),
            Field::Roughness => material().map(|m| m.specular_roughness),
            Field::Ior => material().map(|m| m.specular_ior),
            Field::NormalStrength => material().map(|m| m.normal_strength),
            Field::TextureScale(axis) => material().map(|m| m.texture_scale[axis]),
            Field::TextureOffset(axis) => material().map(|m| m.texture_offset[axis]),
            Field::Metallic => material().map(|m| m.base_metalness),
            Field::Emission => material().map(|m| m.emission().max_element()),
            Field::Exposure => Some(self.settings.exposure),
            Field::WorldStrength => Some(self.scene.world.strength),
            Field::PreviewRotation => Some(self.settings.preview.rotation.to_degrees()),
            Field::PreviewStrength => Some(self.settings.preview.strength),
            Field::PreviewOpacity => Some(self.settings.preview.world_opacity * 100.),
            Field::PreviewBlur => Some(self.settings.preview.background_blur * 100.),
            Field::Samples => Some(self.settings.max_samples as f32),
            Field::Bounces => Some(self.settings.max_bounces as f32),
            Field::DenoiseStart => Some(self.settings.denoise.start_sample as f32),
            Field::CadAdjust(param) => self.adjust_value(param),
            Field::Feature(field) => self.feature_field_value(field),
            Field::Prop(prop) => prop.value(self),
            Field::Model(field) => self.model_field_value(field),
            Field::Sculpt(field) => self.sculpt_field_value(field),
        }
    }

    pub fn field_is_active(&self, field: Field) -> bool {
        self.active_field.as_ref().is_some_and(|(f, _)| *f == field)
    }

    pub(crate) fn field_selection_active(&self, field: Field) -> bool {
        self.field_is_active(field) && self.field_replace
    }

    pub(crate) fn field_edit_text(&self, field: Field) -> String {
        if let Field::Feature(field) = field {
            return self.feature_field_text(field).unwrap_or_default();
        }
        if let Field::Prop(prop) = field
            && let Some(text) = prop.text(self)
        {
            return text;
        }
        if field == Field::Name {
            self.selected
                .and_then(|id| self.scene.object(id))
                .map(|object| object.name.clone())
                .unwrap_or_default()
        } else {
            self.field_numeric_value(field)
                .map(|value| value.to_string())
                .unwrap_or_default()
        }
    }

    pub fn begin_field(&mut self, field: Field, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        if self
            .active_field
            .as_ref()
            .is_some_and(|(active, _)| *active != field || self.field_object != self.selected)
        {
            self.commit_field(cx);
            if self.active_field.is_some() {
                return;
            }
        }
        let text = if let Some((active, text)) = &self.active_field
            && *active == field
        {
            text.clone()
        } else {
            self.field_edit_text(field)
        };
        self.active_field = Some((field, text));
        self.field_object = self.selected;
        self.field_replace = true;
        self.field_marked = None;
        self.panels.reveal_field(field);
        self.pause_to_edit(field);
        self.status = match field {
            Field::Translation(_) => crate::apply_hint!("Local position · m / cm / mm / in / ft"),
            Field::Dimensions(_) => crate::apply_hint!(
                "Local dimensions · Parent transform excluded · m / cm / mm / in / ft"
            ),
            Field::Rotation(_) | Field::PreviewRotation => {
                crate::apply_hint!("Angle · Degrees by default, or use deg / rad")
            }
            Field::Name => crate::apply_hint!("Object name"),
            Field::Feature(field) => crate::timeline::params::entry_hint(field),
            Field::Prop(prop) => prop.hint(),
            Field::Sculpt(field) => field.hint(),
            _ => crate::apply_hint!("Arithmetic supported: (2+3)/4"),
        }
        .into();
        cx.notify();
    }

    pub(crate) fn insert_field_text(&mut self, input: &str, cx: &mut Context<Self>) {
        use crate::text_entry::{EntryKind, InputError};
        let Some((field, text)) = self.active_field.as_mut() else {
            return;
        };
        let is_name = field.is_text();
        if let Err(error) = crate::text_entry::insert(
            text,
            &mut self.field_replace,
            input,
            if is_name {
                EntryKind::Name
            } else {
                EntryKind::Expression
            },
        ) {
            self.status = match error {
                InputError::TooLong if is_name => "That name is too long",
                InputError::TooLong => "That is too long for a value",
                InputError::UnsupportedCharacter if is_name => {
                    "Names must be a single line without control characters"
                }
                InputError::UnsupportedCharacter => {
                    "Use a single numeric expression with arithmetic or supported unit suffixes"
                }
            }
            .into();
        }
        cx.notify();
    }

    fn insert_transform_text(&mut self, input: &str, modifiers: Modifiers, cx: &mut Context<Self>) {
        use crate::text_entry::{EntryKind, InputError};
        let Some(drag) = self.transform_drag.as_mut() else {
            return;
        };
        match crate::text_entry::insert(
            &mut drag.numeric,
            &mut drag.numeric_replace,
            input,
            EntryKind::Transform,
        ) {
            Ok(true) => {
                let snapping = gesture_modifier(modifiers);
                self.update_transform(self.last_mouse, modifiers.shift, snapping, cx)
            }
            Ok(false) => {}
            Err(error) => {
                self.status = match error {
                    InputError::TooLong => "That is too long for a value",
                    InputError::UnsupportedCharacter => {
                        "Use a single numeric expression with arithmetic or supported unit suffixes"
                    }
                }
                .into();
                cx.notify();
            }
        }
    }

    fn advance_field(&mut self, backwards: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((current, _)) = self.active_field.as_ref() else {
            return;
        };
        let current = *current;
        self.commit_field(cx);
        if self.active_field.is_some() {
            return;
        }
        let next = crate::text_entry::next_field(current, backwards, |field| match field {
            Field::Metallic => self
                .active_material()
                .is_some_and(|material| material.shader != ShaderKind::Glass),
            Field::NormalStrength => self
                .active_material()
                .is_some_and(|material| material.textures[TextureSlot::Normal as usize].is_some()),
            Field::Samples | Field::Bounces => self.settings.mode.progressive(),
            Field::DenoiseStart => {
                self.settings.mode.progressive() && self.settings.denoise.viewport
            }
            Field::Feature(field) => self.feature_field_available(field),
            Field::Prop(prop) => prop.available(self),
            Field::Model(crate::edit_tools::ModelField::Modifier(index, param)) => {
                self.modifier_param_shown(index as usize, param)
            }
            Field::Sculpt(field) => self.sculpt_field_shown(field),
            Field::WorldStrength => {
                self.settings.mode.progressive()
                    || (self.settings.mode == RenderMode::MaterialPreview
                        && self.settings.preview.use_scene_world)
            }
            _ => true,
        });
        self.begin_field(next, window, cx);
        self.panels.scroll_to_active_field(next, window, cx);
    }

    /// Apply the value being typed before a press, a command or a menu moves
    /// on from it; Esc is the way to drop one. Text that is not a value is
    /// dropped, and the status says so. A running tool's own value is the
    /// exception: applying the tool without it would commit another size, so
    /// the field stays open and this returns false.
    pub(crate) fn settle_field(&mut self, cx: &mut Context<Self>) -> bool {
        use crate::edit_tools::ModelField;
        let Some((field, text)) = &self.active_field else {
            return true;
        };
        if *text == self.field_edit_text(*field) {
            // Opened and left alone: nothing to report.
            self.active_field = None;
            cx.notify();
            return true;
        }
        self.commit_field(cx);
        let held = match self.active_field {
            Some((Field::Model(ModelField::Tool(_)), _)) => self.model.tool.is_some(),
            Some((Field::Model(ModelField::Modifier(..)), _)) => {
                self.model.modifiers.width_drag.is_some()
            }
            _ => false,
        };
        if !held {
            self.drop_field();
        }
        !held
    }

    /// [`settle_field`](Self::settle_field) where the field cannot stay open.
    pub(crate) fn close_field(&mut self, cx: &mut Context<Self>) {
        if !self.settle_field(cx) {
            self.drop_field();
        }
    }

    /// Close the open field without applying its text. The status holds the
    /// reason, which has to outlast what the user did to move on.
    pub(crate) fn drop_field(&mut self) {
        if self.active_field.take().is_some() {
            self.dropped_text = Some(self.status.clone());
        }
    }

    /// Before painting: say why typed text went away, ahead of the message
    /// of the press or command that followed it.
    fn explain_dropped_text(&mut self) {
        let Some(reason) = self.dropped_text.take() else {
            return;
        };
        let since = std::mem::take(&mut self.status);
        self.status = format!("Value not applied · {reason}");
        if since != reason {
            self.status += &format!(" · {since}");
        }
    }

    /// Whether something that borrows the keyboard is open.
    fn overlay_open(&self) -> bool {
        self.palette_open || self.help_open || self.theme_picker.is_some()
    }

    /// Give the keyboard back to what had it before an overlay opened.
    pub(crate) fn return_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlay_open() {
            return;
        }
        if let Some(focus) = self.overlay_return.take() {
            window.focus(&focus, cx);
        }
    }

    pub(crate) fn commit_field(&mut self, cx: &mut Context<Self>) {
        // Keep invalid input active so users can correct an expression or cancel
        // it. History is recorded only after a valid value actually changes data.
        let Some((field, text)) = self.active_field.clone() else {
            return;
        };
        // An import or an agent can select something else while a value is
        // being typed. It was not meant for that object.
        if field.of_object() && self.field_object != self.selected {
            self.status = "The selection changed · Select the object to type it again".into();
            self.drop_field();
            cx.notify();
            return;
        }
        self.end_uv_drag(false, cx);
        // Selection is independent of modification: selecting all of an edited
        // expression must not turn Return or Tab into a silent cancellation.
        if text == self.field_edit_text(field) {
            self.active_field = None;
            self.status = "Value unchanged".into();
            cx.notify();
            return;
        }
        self.end_live_tool_for(field, cx);
        if let Field::CadAdjust(param) = field {
            // Amends the last operation within its own undo step.
            self.commit_adjust(param, &text, cx);
            return;
        }
        if let Field::Feature(field) = field {
            self.commit_feature_field(field, &text, cx);
            return;
        }
        if let Field::Prop(prop) = field {
            self.commit_prop(prop, &text, cx);
            return;
        }
        if let Field::Model(field) = field {
            self.commit_model_field(field, &text, cx);
            return;
        }
        if let Field::Sculpt(field) = field {
            self.commit_sculpt_field(field, &text, cx);
            return;
        }
        if field == Field::Name {
            let name = text.trim();
            if name.is_empty() || name.len() > crate::text_entry::MAX_BYTES {
                self.status = if name.is_empty() {
                    "Enter a name"
                } else {
                    "That name is too long"
                }
                .into();
                cx.notify();
                return;
            }
            let Some(object) = self.selected.and_then(|id| self.scene.object(id)) else {
                self.status = "Select an object first".into();
                cx.notify();
                return;
            };
            self.active_field = None;
            if object.name == name {
                self.status = "Name unchanged".into();
                cx.notify();
                return;
            }
            let id = object.id;
            self.history.checkpoint(&self.scene);
            self.scene.object_mut(id).unwrap().name = name.to_owned();
            self.mark_edited();
            self.status = "Object renamed".into();
            self.invalidate(true, cx);
            return;
        }
        let parsed = match field {
            Field::Translation(_) | Field::Dimensions(_) => crate::transform::distance_value(&text),
            Field::Rotation(_) | Field::PreviewRotation => crate::transform::angle_value(&text),
            Field::PreviewOpacity | Field::PreviewBlur => {
                crate::props::parse_with_units(&text, &["%"])
            }
            Field::PreviewStrength | Field::NormalStrength => {
                crate::props::parse_with_units(&text, &["×"])
            }
            Field::DenoiseStart => crate::props::parse_with_units(&text, &["spp"]),
            _ => crate::transform::numeric_value(&text),
        };
        let Some(value) = parsed else {
            self.status = match field {
                Field::Translation(_) | Field::Dimensions(_) => {
                    "Enter a distance expression, e.g. 25mm, 1/8in or 1m+2cm"
                }
                Field::Rotation(_) | Field::PreviewRotation => {
                    "Enter an angle expression, e.g. 90, 45deg or 1.57rad"
                }
                Field::PreviewOpacity | Field::PreviewBlur => "Enter a percentage, e.g. 50 or 50%",
                _ => "Enter a number, e.g. 3 or (2+3)/4",
            }
            .into();
            cx.notify();
            return;
        };
        if matches!(field, Field::Scale(_)) && !(1e-5..=1e6).contains(&value.abs()) {
            self.status = "Scale magnitude must be between 0.00001 and 1000000; negative values mirror the object".into();
            cx.notify();
            return;
        }
        if matches!(field, Field::Translation(_)) && value.abs() > 1e8 {
            self.status = "Position must be within ±100000000 metres".into();
            cx.notify();
            return;
        }
        let dimension_scale = if let Field::Dimensions(axis) = field {
            let result = self
                .selected_object()
                .ok_or("Select a mesh object first")
                .and_then(|object| {
                    crate::transform::scale_for_dimension(
                        &object.mesh.positions,
                        object.transform.scale,
                        axis,
                        value,
                    )
                });
            match result {
                Ok(scale) => Some(scale),
                Err(error) => {
                    self.status = error.into();
                    cx.notify();
                    return;
                }
            }
        } else {
            None
        };
        if matches!(
            field,
            Field::PreviewRotation
                | Field::PreviewStrength
                | Field::PreviewOpacity
                | Field::PreviewBlur
        ) {
            match field {
                Field::PreviewRotation => {
                    self.settings.preview.rotation = value.rem_euclid(std::f32::consts::TAU)
                }
                Field::PreviewStrength => self.settings.preview.strength = value.clamp(0., 10.),
                Field::PreviewOpacity => {
                    self.settings.preview.world_opacity = value.clamp(0., 100.) / 100.
                }
                Field::PreviewBlur => {
                    self.settings.preview.background_blur = value.clamp(0., 100.) / 100.
                }
                _ => unreachable!(),
            }
            self.active_field = None;
            self.status = "Preview lighting updated".into();
            self.invalidate(false, cx);
            return;
        }
        let geometry = !matches!(
            field,
            Field::Exposure
                | Field::WorldStrength
                | Field::Samples
                | Field::Bounces
                | Field::DenoiseStart
        );
        let placed = matches!(field, Field::Translation(_) | Field::Rotation(_))
            && self
                .selected
                .is_some_and(|id| self.scene.object(id).is_some());
        if geometry && !placed && self.selected_object().is_none() {
            self.status = "Select a mesh object first".into();
            cx.notify();
            return;
        }
        let before = self.scene.clone();
        match field {
            Field::Exposure => self.settings.exposure = value.clamp(-10., 10.),
            Field::WorldStrength => self.scene.world.strength = value.clamp(0., 100.),
            Field::Samples => self.settings.max_samples = (value as u32).clamp(1, 4096),
            Field::Bounces => self.settings.max_bounces = (value as u32).clamp(1, 32),
            Field::DenoiseStart => {
                self.settings.denoise.start_sample = (value as u32).clamp(1, 4096)
            }
            _ => {
                if let Some(id) = self.selected {
                    match field {
                        Field::Color(axis) => {
                            self.active_material_mut().unwrap().base_color[axis] =
                                srgb_to_linear(value.clamp(0., 1.))
                        }
                        Field::Roughness => {
                            self.active_material_mut().unwrap().specular_roughness =
                                value.clamp(0.02, 1.)
                        }
                        Field::Ior => {
                            self.active_material_mut().unwrap().specular_ior =
                                value.clamp(1.01, 3.0)
                        }
                        Field::NormalStrength => {
                            self.active_material_mut().unwrap().normal_strength =
                                value.clamp(0.0, 4.0)
                        }
                        Field::TextureScale(axis) => {
                            self.active_material_mut().unwrap().texture_scale[axis] =
                                value.clamp(0.001, 1000.0)
                        }
                        Field::TextureOffset(axis) => {
                            self.active_material_mut().unwrap().texture_offset[axis] =
                                value.clamp(-1000.0, 1000.0)
                        }
                        Field::Metallic => {
                            self.active_material_mut().unwrap().base_metalness = value.clamp(0., 1.)
                        }
                        Field::Emission => self
                            .active_material_mut()
                            .unwrap()
                            .set_emission(Vec3::splat(value.clamp(0., 1000.))),
                        Field::Translation(axis) => {
                            self.scene.object_mut(id).unwrap().transform.translation[axis] = value
                        }
                        Field::Rotation(axis) => {
                            // As typed: 360 is a turn to animate, and 270 is
                            // not a quarter turn the other way.
                            let value = if value.abs() > MAX_TYPED_TURNS * std::f32::consts::TAU {
                                value.rem_euclid(std::f32::consts::TAU)
                            } else {
                                value
                            };
                            self.scene.object_mut(id).unwrap().transform.rotation[axis] = value;
                        }
                        Field::Scale(axis) => {
                            self.scene.object_mut(id).unwrap().transform.scale[axis] = value
                        }
                        Field::Dimensions(axis) => {
                            self.scene.object_mut(id).unwrap().transform.scale[axis] =
                                dimension_scale.unwrap()
                        }
                        _ => {}
                    }
                }
            }
        }
        self.scene.render.exposure = self.settings.exposure;
        self.scene.render.max_samples = self.settings.max_samples;
        self.scene.render.max_bounces = self.settings.max_bounces;
        self.scene.render.denoise = self.settings.denoise;
        self.active_field = None;
        if self.scene == before {
            self.status = "Value unchanged".into();
            cx.notify();
            return;
        }
        // A scrub records one undo step when the drag ends.
        if !self.panels.is_scrubbing() {
            self.history.checkpoint(&before);
        }
        self.mark_edited();
        self.status = "Value updated".into();
        self.after_field_commit(field);
        self.invalidate(geometry, cx);
    }

    pub(crate) fn restore_render_preferences(&mut self) {
        self.settings.exposure = self.scene.render.exposure;
        self.settings.max_samples = self.scene.render.max_samples;
        self.settings.max_bounces = self.scene.render.max_bounces;
        self.settings.denoise = self.scene.render.denoise;
        crate::ui::render_tab::sync_settings(&self.scene, &mut self.settings);
    }

    pub(crate) fn open_shading_pie(&mut self, pointer: Vec2, cx: &mut Context<Self>) {
        self.preview_open = false;
        let bounds = self.bounds.get();
        let min = Vec2::new(bounds.left().into(), bounds.top().into());
        let max = Vec2::new(bounds.right().into(), bounds.bottom().into());
        self.navigation = None;
        self.shading_pie = Some(ShadingPie::new(pointer, min, max));
        cx.notify();
    }

    pub(crate) fn close_shading_pie(&mut self, cx: &mut Context<Self>) {
        if self.shading_pie.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn on_key_up(
        &mut self,
        event: &KeyUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.key == "z"
            && let Some(pie) = self.shading_pie.as_mut()
        {
            if let Some(mode) = pie.release_trigger() {
                self.execute(Command::SetMode(mode), window, cx);
            } else {
                cx.notify();
            }
            cx.stop_propagation();
        }
    }

    pub(crate) fn on_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.updates.restart_pending {
            cx.stop_propagation();
            return;
        }
        if self.updates.open {
            if event.keystroke.key == "escape" {
                self.updates.open = false;
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let workspace = workspace_command(key, mods);
        // Saving works wherever the keyboard is: a save that silently does
        // nothing is found out too late.
        if let Some(command @ (Command::Save | Command::SaveAs)) = workspace {
            if !event.is_held {
                self.execute(command, window, cx);
            }
            cx.stop_propagation();
            return;
        }
        if crate::ui::dock::key(self, event, window, cx) {
            cx.stop_propagation();
            return;
        }
        if self.handle_menu_key(event, window, cx) {
            cx.stop_propagation();
            return;
        }
        if let Some(dialog) = self.stl_dialog.as_mut() {
            match key {
                "escape" => self.stl_dialog = None,
                "enter" if !event.is_held => self.confirm_stl_dialog(cx),
                "left" | "right" => dialog.unit = dialog.unit.cycle(key == "left"),
                "tab" if dialog.direction == StlDirection::Export => {
                    dialog.selected_only = !dialog.selected_only
                }
                _ => {}
            }
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if key == "t" && command_modifier(mods) && mods.shift {
            if !event.is_held {
                self.execute(Command::ToggleTheme, window, cx);
            }
            cx.stop_propagation();
            return;
        }
        if let Some(picker) = &mut self.theme_picker {
            match key {
                "escape" => self.cancel_theme(cx),
                "up" => picker.navigate(-1),
                "down" => picker.navigate(1),
                "enter" => {
                    if let Some(theme) = picker.selected() {
                        self.apply_theme(theme, cx);
                    }
                }
                "backspace" => {
                    picker.query.pop();
                    picker.index = 0;
                }
                _ => {
                    if !mods.platform
                        && !mods.control
                        && !mods.alt
                        && let Some(chars) = &event.keystroke.key_char
                        && !chars.chars().any(char::is_control)
                        && picker.query.len() < 80
                    {
                        picker.query.push_str(chars);
                        picker.index = 0;
                    }
                }
            }
            self.return_focus(window, cx);
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if self.shading_pie.is_some() {
            if key == "escape" {
                self.close_shading_pie(cx);
            } else if !mods.platform && !mods.control && !mods.alt {
                if let Some(mode) = ShadingPie::mode_for_key(key) {
                    if matches!(key, "up" | "down" | "left" | "right") {
                        self.shading_pie.as_mut().unwrap().hovered = Some(mode);
                        cx.notify();
                    } else {
                        self.execute(Command::SetMode(mode), window, cx);
                    }
                } else if key == "enter"
                    && let Some(mode) = self.shading_pie.as_ref().and_then(|p| p.hovered)
                {
                    self.execute(Command::SetMode(mode), window, cx);
                }
            }
            cx.stop_propagation();
            return;
        }
        if self.code_editor_focused(window, cx) {
            // The editor has its own undo and leaves these alone.
            if let Some(command) =
                workspace.filter(|command| !matches!(command, Command::Undo | Command::Redo))
            {
                if !event.is_held {
                    self.execute(command, window, cx);
                }
                cx.stop_propagation();
            }
            return;
        }
        if key == "escape" && self.close_material_popovers(cx) {
            cx.stop_propagation();
            return;
        }
        if self.help_open {
            if matches!(key, "escape" | "h" | "?") {
                self.help_open = false;
                self.return_focus(window, cx);
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        if self.palette_open {
            let commands = self.palette_items();
            match key {
                "escape" => self.palette_open = false,
                "k" if command_modifier(mods) => self.palette_open = false,
                "up" => self.palette_index = self.palette_index.saturating_sub(1),
                "down" => {
                    self.palette_index =
                        (self.palette_index + 1).min(commands.len().saturating_sub(1))
                }
                "enter" => {
                    if self.palette_expand_more(self.palette_index) {
                        // A folded group opened in place; nothing ran.
                    } else if let Some((_, _, command)) = commands.get(self.palette_index) {
                        if let Some(reason) = self.command_unavailable(*command) {
                            self.status = reason.into();
                            cx.notify();
                            cx.stop_propagation();
                            return;
                        }
                        self.panels.remember_command(*command);
                        // Closed last: the command has to know it came from
                        // here, to return the keyboard.
                        self.execute(*command, window, cx);
                        self.palette_open = false;
                    }
                }
                "backspace" => {
                    self.palette_query.pop();
                    self.palette_index = 0;
                }
                _ => {
                    if !mods.platform
                        && !mods.control
                        && let Some(chars) = &event.keystroke.key_char
                        && !chars.chars().any(char::is_control)
                        && self.palette_query.len() < 80
                    {
                        self.palette_query.push_str(chars);
                        self.palette_index = 0;
                    }
                }
            }
            self.return_focus(window, cx);
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if self.active_field.is_some() {
            match key {
                "enter" => self.commit_field(cx),
                "tab" if !mods.platform && !mods.control && !mods.alt => {
                    self.advance_field(mods.shift, window, cx);
                }
                "a" if command_modifier(mods) => {
                    self.field_replace = true;
                    self.status = "All text selected · Type or paste to replace".into();
                    cx.notify();
                }
                "c" if command_modifier(mods) => {
                    let text = self.active_field.as_ref().unwrap().1.clone();
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                "v" if command_modifier(mods) => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        self.insert_field_text(&text, cx);
                    }
                }
                "escape" => {
                    self.active_field = None;
                    self.status = "Value edit cancelled".into();
                    cx.notify();
                }
                "backspace" | "delete" => {
                    let (_, text) = self.active_field.as_mut().unwrap();
                    let erase = if key == "delete" {
                        crate::text_entry::Erase::Delete
                    } else if cfg!(target_os = "macos") && mods.platform {
                        crate::text_entry::Erase::ToStart
                    } else if mods.alt || (cfg!(not(target_os = "macos")) && mods.control) {
                        crate::text_entry::Erase::PreviousWord
                    } else {
                        crate::text_entry::Erase::Backspace
                    };
                    crate::text_entry::erase(text, &mut self.field_replace, erase);
                    cx.notify();
                }
                _ => {
                    if let Some(command) = workspace {
                        if !event.is_held {
                            self.execute(command, window, cx);
                        }
                    } else if !mods.platform && !mods.control && self.system_types_into_field() {
                        // Left to go on to the input method.
                        return;
                    } else if !mods.platform
                        && !mods.control
                        && let Some(chars) = &event.keystroke.key_char
                    {
                        self.insert_field_text(chars, cx);
                    }
                }
            }
            cx.stop_propagation();
            return;
        }
        if self.preview_open {
            match key {
                "escape" => {
                    self.preview_open = false;
                    cx.notify();
                }
                "z" if !mods.platform && !mods.control && !mods.alt && !mods.shift => {
                    if !event.is_held {
                        let pointer = window.mouse_position();
                        self.open_shading_pie(Vec2::new(pointer.x.into(), pointer.y.into()), cx);
                    }
                }
                _ => {
                    if let Some(command) = workspace.filter(|_| !event.is_held) {
                        self.execute(command, window, cx);
                    }
                }
            }
            cx.stop_propagation();
            return;
        }
        if self.sculpt_key(event, window, cx) {
            cx.stop_propagation();
            return;
        }
        if self.model_key(event, window, cx) {
            cx.stop_propagation();
            return;
        }
        if self.box_select.is_some() {
            if key == "escape" {
                self.box_select = None;
                self.status = "Box selection cancelled".into();
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        if self.transform_drag.is_some() {
            match key {
                "escape" => self.finish_transform(true, cx),
                "enter" => self.finish_transform(false, cx),
                "a" if command_modifier(mods) => {
                    self.transform_drag.as_mut().unwrap().numeric_replace = true;
                    self.status = "Numeric input selected · Type or paste to replace".into();
                    cx.notify();
                }
                "c" if command_modifier(mods) => {
                    let text = &self.transform_drag.as_ref().unwrap().numeric;
                    if !text.is_empty() {
                        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                    }
                }
                "v" if command_modifier(mods) => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        self.insert_transform_text(&text, mods, cx);
                    }
                }
                "x" | "y" | "z" if !mods.platform && !mods.control && !mods.alt => {
                    self.transform_drag.as_mut().unwrap().constraint.cycle(
                        match key {
                            "x" => 0,
                            "y" => 1,
                            _ => 2,
                        },
                        mods.shift,
                    );
                    self.update_transform(self.last_mouse, mods.shift, gesture_modifier(mods), cx);
                }
                "backspace" | "delete" => {
                    let drag = self.transform_drag.as_mut().unwrap();
                    let erase = if key == "delete" {
                        crate::text_entry::Erase::Delete
                    } else if cfg!(target_os = "macos") && mods.platform {
                        crate::text_entry::Erase::ToStart
                    } else if mods.alt || (cfg!(not(target_os = "macos")) && mods.control) {
                        crate::text_entry::Erase::PreviousWord
                    } else {
                        crate::text_entry::Erase::Backspace
                    };
                    if crate::text_entry::erase(&mut drag.numeric, &mut drag.numeric_replace, erase)
                    {
                        self.update_transform(
                            self.last_mouse,
                            mods.shift,
                            gesture_modifier(mods),
                            cx,
                        );
                    } else {
                        cx.notify();
                    }
                }
                _ => {
                    if !mods.platform
                        && !mods.control
                        && let Some(chars) = &event.keystroke.key_char
                    {
                        self.insert_transform_text(chars, mods, cx);
                    }
                }
            }
            cx.stop_propagation();
            return;
        }
        // A running tool owns the keyboard first; then the timeline (its
        // open menu, or ← → Esc Delete Return F2 with a feature selected),
        // then part editing and the tools' entry keys.
        if self.cad_tool_active() && self.cad_tool_key(event, window, cx) {
            cx.stop_propagation();
            return;
        }
        if self.anim_key(event, window, cx) {
            cx.stop_propagation();
            return;
        }
        // The timeline only claims keys while a part (not a sketch) is
        // active, and its open context menu takes every key.
        if self.timeline_key(event, window, cx) {
            cx.stop_propagation();
            return;
        }
        if self.cad_tool_key(event, window, cx) {
            cx.stop_propagation();
            return;
        }
        if self.draw_key(event, window, cx) {
            cx.stop_propagation();
            return;
        }
        let command = if workspace.is_some() {
            workspace
        } else if command_modifier(mods) {
            match key {
                "d" => Some(Command::Duplicate),
                "b" => Some(Command::Bevel),
                "i" => Some(Command::InvertSelection),
                _ => None,
            }
        } else if mods.platform || mods.control {
            None
        } else {
            match key {
                "escape" => {
                    self.box_select = None;
                    self.palette_open = false;
                    self.help_open = false;
                    self.preview_open = false;
                    cx.notify();
                    None
                }
                "g" | "r" | "s" => {
                    self.find_pointer(window);
                    self.start_transform(
                        match key {
                            "g" => Tool::Move,
                            "r" => Tool::Rotate,
                            _ => Tool::Scale,
                        },
                        None,
                        true,
                        cx,
                    );
                    None
                }
                "tab" => Some(Command::ToggleEdit),
                "e" => Some(Command::Extrude),
                "d" if mods.shift => Some(Command::Duplicate),
                "a" if mods.alt => Some(Command::DeselectAll),
                "a" if mods.shift => Some(Command::TogglePalette),
                "a" => Some(Command::SelectAll),
                "b" => Some(Command::BoxSelect),
                "l" => Some(Command::SelectLinked),
                "i" => Some(Command::Inset),
                "backspace" | "delete" => Some(Command::Delete),
                "f" | "`" | "." | "decimal" if !mods.alt && !mods.shift => {
                    Some(Command::FrameSelected)
                }
                "1" if self.edit_mode.is_component() && !mods.alt => {
                    Some(Command::SetEditMode(EditMode::Vertex))
                }
                "2" if self.edit_mode.is_component() => Some(Command::SetEditMode(EditMode::Edge)),
                "3" if self.edit_mode.is_component() && !mods.alt => {
                    Some(Command::SetEditMode(EditMode::Face))
                }
                "1" if mods.alt => Some(Command::ViewBack),
                "3" if mods.alt => Some(Command::ViewLeft),
                "7" if mods.alt => Some(Command::ViewBottom),
                "1" => Some(Command::ViewFront),
                "3" => Some(Command::ViewRight),
                "7" => Some(Command::ViewTop),
                "home" => Some(Command::FrameAll),
                "m" if mods.shift => Some(Command::ToggleMeasurements),
                "5" => Some(Command::ToggleProjection),
                "0" => Some(Command::ViewPerspective),
                "z" if !mods.alt && !mods.shift => {
                    if !event.is_held {
                        let pointer = window.mouse_position();
                        self.open_shading_pie(Vec2::new(pointer.x.into(), pointer.y.into()), cx);
                    }
                    cx.stop_propagation();
                    None
                }
                "x" => Some(Command::SetMode(RenderMode::Solid)),
                "c" => Some(Command::SetMode(RenderMode::MaterialPreview)),
                "v" => Some(Command::SetMode(RenderMode::Rendered)),
                "h" | "?" => Some(Command::ToggleHelp),
                "space" => Some(Command::TogglePalette),
                "q" => Some(Command::SetTool(Tool::Select)),
                _ => None,
            }
        };
        if let Some(command) = command {
            self.execute(command, window, cx);
            cx.stop_propagation();
        }
    }
}

impl Render for Studio {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.draw_started = crate::platform::Instant::now();
        self.pacing.waited = std::time::Duration::ZERO;
        // The viewport backdrop follows the theme, including live previews in
        // the theme picker. Re-render only when the light/dark side changes.
        let colors = self.theme_colors();
        let light = !colors.dark;
        let ghost = self.is_drawing();
        if self.settings.light_viewport != light
            || self.settings.selection_rgb != colors.accent
            || self.settings.ghost_scene != ghost
        {
            self.settings.light_viewport = light;
            self.settings.selection_rgb = colors.accent;
            self.settings.ghost_scene = ghost;
            self.invalidate(false, cx);
        }
        self.sync_material_editor(window, cx);
        self.sync_inspector_context();
        self.follow_draw_camera();
        self.explain_dropped_text();
        let viewport = self.viewport(cx);
        let chrome = crate::ui::render(self, viewport, window, cx);
        div()
            .id("supersolid-root")
            .size_full()
            .track_focus(&self.focus)
            .on_drop(cx.listener(|s, paths: &ExternalPaths, _, cx| s.open_dropped(paths, cx)))
            .on_key_down(cx.listener(Self::on_key))
            .on_key_up(cx.listener(Self::on_key_up))
            .on_modifiers_changed(cx.listener(|s, event: &ModifiersChangedEvent, _, cx| {
                s.modifiers_changed(event.modifiers, cx);
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_released))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::mouse_released))
            .child(chrome)
            .child(self.field_input(cx))
    }
}

/// The shortcuts of the workspace itself, which stay in force while a value
/// or shader code is being typed.
fn workspace_command(key: &str, mods: Modifiers) -> Option<Command> {
    if !command_modifier(mods) {
        return None;
    }
    Some(match key {
        "s" if mods.shift => Command::SaveAs,
        "s" => Command::Save,
        "o" => Command::Open,
        "n" => Command::New,
        "z" if mods.shift => Command::Redo,
        "z" => Command::Undo,
        "y" if cfg!(not(target_os = "macos")) => Command::Redo,
        "k" => Command::TogglePalette,
        _ => return None,
    })
}

/// The app's preview lighting at startup and after Reset: the renderer's
/// default with the scene's own lights on, so lamps placed in the scene show
/// in Material Preview.
pub(crate) fn default_preview() -> PreviewSettings {
    PreviewSettings {
        scene_lights: true,
        ..Default::default()
    }
}

/// A status line with the first of the notes a file came with and how many
/// more there are.
fn with_notes(status: String, notes: &[String]) -> String {
    match notes {
        [] => status,
        [note] => format!("{status} · {note}"),
        [note, rest @ ..] => format!("{status} · {note} (+{} more)", rest.len()),
    }
}

fn extension_of(path: &std::path::Path) -> String {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default()
}

/// Files that add to the open project instead of replacing it.
fn is_import(extension: &str) -> bool {
    matches!(extension, "gltf" | "glb" | "obj" | "stl" | "step" | "stp")
}

fn file_stem(path: &std::path::Path) -> String {
    path.file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn linear_to_srgb(value: f32) -> f32 {
    if value <= 0.0031308 {
        value * 12.92
    } else {
        1.055 * value.powf(1. / 2.4) - 0.055
    }
}
fn srgb_to_linear(value: f32) -> f32 {
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

/// Every palette command, grouped in the order the palette draws its sections
/// (see `ui::commands::command_group`). Shortcuts use the keycap format.
pub(crate) fn palette_commands(query: &str) -> Vec<(&'static str, &'static str, Command)> {
    use crate::cad::{CadCommand, PartShape};
    use crate::timeline::TimelineCommand;
    use supersolid_core::FeatureOperation;
    let query = query.to_lowercase();
    [
        // File
        (
            "New project",
            platform_shortcut("⌘ N", "Ctrl+N"),
            Command::New,
        ),
        (
            "Open project…",
            platform_shortcut("⌘ O", "Ctrl+O"),
            Command::Open,
        ),
        (
            "Save project",
            platform_shortcut("⌘ S", "Ctrl+S"),
            Command::Save,
        ),
        (
            "Save project as…",
            platform_shortcut("⇧ ⌘ S", "Ctrl+Shift+S"),
            Command::SaveAs,
        ),
        ("Import Wavefront OBJ…", "", Command::ImportObj),
        ("Import STL…", "", Command::ImportStl),
        ("Export image…", "", Command::ExportImage),
        ("Export Wavefront OBJ…", "", Command::ExportObj),
        ("Export STL…", "", Command::ExportStl),
        ("Import glTF (.gltf, .glb)…", "", Command::ImportGltf),
        ("Export glTF (.glb, .gltf)…", "", Command::ExportGltf),
        ("Import STEP…", "", Command::Cad(CadCommand::ImportStep)),
        ("Export STEP…", "", Command::Cad(CadCommand::ExportStep)),
        // Add
        ("Add cube mesh", "", Command::Add(Primitive::Cube)),
        ("Add sphere mesh", "", Command::Add(Primitive::Sphere)),
        ("Add cylinder mesh", "", Command::Add(Primitive::Cylinder)),
        ("Add torus mesh", "", Command::Add(Primitive::Torus)),
        ("Add plane mesh", "", Command::Add(Primitive::Plane)),
        (
            "Add point light",
            "",
            crate::ui::light_inspector::add_command(supersolid_core::LightKind::Point),
        ),
        (
            "Add spot light",
            "",
            crate::ui::light_inspector::add_command(supersolid_core::LightKind::Spot),
        ),
        (
            "Add sun light",
            "",
            crate::ui::light_inspector::add_command(supersolid_core::LightKind::Sun),
        ),
        (
            "Add area light",
            "",
            crate::ui::light_inspector::add_command(supersolid_core::LightKind::Area),
        ),
        (
            "Add three-point light rig",
            "",
            crate::ui::light_inspector::rig_command(),
        ),
        // Draw
        (
            "New sketch",
            "D",
            Command::Draw(crate::sketch::DrawCommand::NewSketch),
        ),
        (
            "Edit sketch",
            "Return",
            Command::Draw(crate::sketch::DrawCommand::EditSketch),
        ),
        (
            "Finish sketch",
            "Return",
            Command::Draw(crate::sketch::DrawCommand::Finish),
        ),
        // Part
        (
            "Add box part",
            "",
            Command::Cad(CadCommand::AddPart(PartShape::Box)),
        ),
        (
            "Add cylinder part",
            "",
            Command::Cad(CadCommand::AddPart(PartShape::Cylinder)),
        ),
        (
            "Add sphere part",
            "",
            Command::Cad(CadCommand::AddPart(PartShape::Sphere)),
        ),
        (
            "Boolean join",
            "",
            Command::Cad(CadCommand::Combine(FeatureOperation::Join)),
        ),
        (
            "Boolean cut",
            "",
            Command::Cad(CadCommand::Combine(FeatureOperation::Cut)),
        ),
        (
            "Boolean intersect",
            "",
            Command::Cad(CadCommand::Combine(FeatureOperation::Intersect)),
        ),
        (
            "Convert to part",
            "",
            Command::Cad(CadCommand::ConvertToPart),
        ),
        (
            "Convert to mesh",
            "",
            Command::Cad(CadCommand::ConvertToMesh),
        ),
        (
            "Extrude sketch as a new part",
            "",
            Command::Cad(CadCommand::ExtrudeSketch),
        ),
        (
            "Extrude sketch regions",
            "E",
            Command::CadTool(crate::cad_tools::ToolCommand::Extrude),
        ),
        (
            "Revolve sketch regions",
            "⇧ R",
            Command::CadTool(crate::cad_tools::ToolCommand::Revolve),
        ),
        (
            "Push/Pull faces",
            "P",
            Command::CadTool(crate::cad_tools::ToolCommand::PushPull),
        ),
        (
            "Chamfer edges",
            platform_shortcut("⌘ B", "Ctrl+B"),
            Command::CadTool(crate::cad_tools::ToolCommand::Chamfer),
        ),
        (
            "Sketch on face",
            "D",
            Command::CadTool(crate::cad_tools::ToolCommand::SketchOnFace),
        ),
        // Timeline (the selected part's history)
        (
            "Edit feature sketch",
            "Return",
            Command::Timeline(TimelineCommand::EditSketch),
        ),
        (
            "Rename feature",
            "F2",
            Command::Timeline(TimelineCommand::Rename),
        ),
        (
            "Suppress or unsuppress feature",
            "",
            Command::Timeline(TimelineCommand::ToggleSuppress),
        ),
        (
            "Delete feature",
            "Delete",
            Command::Timeline(TimelineCommand::Delete),
        ),
        (
            "Roll back to selected feature",
            "",
            Command::Timeline(TimelineCommand::RollBackHere),
        ),
        (
            "Roll back one feature",
            "⇧ ←",
            Command::Timeline(TimelineCommand::StepMarker(-1)),
        ),
        (
            "Roll forward one feature",
            "⇧ →",
            Command::Timeline(TimelineCommand::StepMarker(1)),
        ),
        (
            "Roll to end",
            "",
            Command::Timeline(TimelineCommand::RollToEnd),
        ),
        (
            "Previous feature",
            "←",
            Command::Timeline(TimelineCommand::Previous),
        ),
        (
            "Next feature",
            "→",
            Command::Timeline(TimelineCommand::Next),
        ),
        // Object
        ("Duplicate selection", "⇧ D", Command::Duplicate),
        ("Delete selection", "Delete", Command::Delete),
        ("Apply object scale", "", Command::ApplyScale),
        (
            "Apply object rotation and scale",
            "",
            Command::ApplyRotationScale,
        ),
        ("Origin to geometry center", "", Command::CenterOrigin),
        // Mesh
        ("Extrude face region", "E", Command::Extrude),
        ("Inset face region", "I", Command::Inset),
        ("Bevel convex mesh edges", "", Command::Bevel),
        ("Subdivide mesh", "", Command::Subdivide),
        ("Triangulate faces", "", Command::Triangulate),
        ("Flip face normals", "", Command::FlipNormals),
        (
            "Recalculate normals outside",
            "",
            Command::RecalculateNormals,
        ),
        // Select
        ("Select all components", "A", Command::SelectAll),
        (
            "Deselect all components",
            platform_shortcut("⌥ A", "Alt+A"),
            Command::DeselectAll,
        ),
        (
            "Invert component selection",
            platform_shortcut("⌘ I", "Ctrl+I"),
            Command::InvertSelection,
        ),
        ("Select linked components", "L", Command::SelectLinked),
        ("Box select components", "B", Command::BoxSelect),
        (
            "Object edit mode",
            "Tab",
            Command::SetEditMode(EditMode::Object),
        ),
        (
            "Vertex edit mode",
            "1 in edit mode",
            Command::SetEditMode(EditMode::Vertex),
        ),
        (
            "Edge edit mode",
            "2 in edit mode",
            Command::SetEditMode(EditMode::Edge),
        ),
        (
            "Face edit mode",
            "3 in edit mode",
            Command::SetEditMode(EditMode::Face),
        ),
        // Shading
        (
            "Wireframe viewport",
            "Z then 4",
            Command::SetMode(RenderMode::Wireframe),
        ),
        ("Solid viewport", "X", Command::SetMode(RenderMode::Solid)),
        (
            "Material preview",
            "C",
            Command::SetMode(RenderMode::MaterialPreview),
        ),
        (
            "Rendered viewport",
            "V",
            Command::SetMode(RenderMode::Rendered),
        ),
        (
            "Material preview lighting",
            "",
            Command::TogglePreviewSettings,
        ),
        (
            "PBR surface shader",
            "",
            Command::SetShader(ShaderKind::Pbr),
        ),
        (
            "Glass surface shader",
            "",
            Command::SetShader(ShaderKind::Glass),
        ),
        ("Custom surface shader", "", Command::EditShader),
        (
            "Node editor",
            "",
            Command::Dock(crate::ui::dock::DockCommand::Show("nodes")),
        ),
        (
            "Shader code",
            "",
            Command::Dock(crate::ui::dock::DockCommand::Show("code")),
        ),
        (
            "Show or hide the bottom dock",
            "",
            Command::Dock(crate::ui::dock::DockCommand::Toggle),
        ),
        (
            "Toggle viewport AI denoising",
            "",
            Command::ToggleViewportDenoise,
        ),
        (
            "Toggle render export AI denoising",
            "",
            Command::ToggleRenderDenoise,
        ),
        (
            "Toggle fast GPU denoising preview",
            "",
            Command::ToggleFastDenoise,
        ),
        // View
        ("Frame selection", "F", Command::FrameSelected),
        ("Frame all visible geometry", "Home", Command::FrameAll),
        ("Perspective view", "0", Command::ViewPerspective),
        (
            "Toggle perspective / orthographic",
            "5",
            Command::ToggleProjection,
        ),
        ("Front view", "1", Command::ViewFront),
        (
            "Back view",
            platform_shortcut("⌥ 1", "Alt+1"),
            Command::ViewBack,
        ),
        ("Right view", "3", Command::ViewRight),
        (
            "Left view",
            platform_shortcut("⌥ 3", "Alt+3"),
            Command::ViewLeft,
        ),
        ("Top view", "7", Command::ViewTop),
        (
            "Bottom view",
            platform_shortcut("⌥ 7", "Alt+7"),
            Command::ViewBottom,
        ),
        ("Toggle grid", "", Command::ToggleGrid),
        (
            "Toggle selection measurements",
            "⇧ M",
            Command::ToggleMeasurements,
        ),
        // Workspace
        ("Keyboard shortcuts", "?", Command::ToggleHelp),
        (
            "Color theme…",
            platform_shortcut("⇧ ⌘ T", "Ctrl+Shift+T"),
            Command::ToggleTheme,
        ),
        ("Check for updates…", "", Command::CheckForUpdates),
        ("Update preferences…", "", Command::ToggleUpdates),
    ]
    .into_iter()
    .chain(crate::anim::palette_commands())
    .chain(crate::edit_tools::palette_commands())
    .chain(crate::sculpt::hud::palette_commands())
    .filter(|(label, _, _)| {
        query
            .split_whitespace()
            .all(|word| label.to_lowercase().contains(word))
    })
    .collect()
}

impl Studio {
    /// Use one filtered list for drawing and keyboard dispatch so scoped menus
    /// cannot execute an item from the unrestricted command palette. See
    /// `ui::overlays::palette` for the order: commands for the selection,
    /// recent commands, then every group; or ranked search results.
    pub(crate) fn palette_items(&self) -> Vec<(&'static str, &'static str, Command)> {
        self.palette_entries()
            .into_iter()
            .map(|entry| (entry.label, entry.shortcut, entry.command))
            .collect()
    }

    /// Why a palette command cannot run now (shown on its row), if so.
    pub(crate) fn command_unavailable(&self, command: Command) -> Option<&'static str> {
        match command {
            // Draw and Sculpt have their own meaning for these.
            Command::Delete | Command::Duplicate | Command::Subdivide
                if self.is_drawing() || self.is_sculpting() =>
            {
                None
            }
            Command::Delete | Command::Duplicate => self.nothing_to_edit(),
            Command::Subdivide => self.nothing_to_edit().or_else(|| {
                self.selected
                    .is_none_or(|id| self.scene.object_mesh(id).is_none())
                    .then_some("Select a mesh first")
            }),
            _ => crate::exchange::export_unavailable(&self.scene, command),
        }
    }

    /// Why no object can be edited, when none can: nothing is selected, or
    /// all of it is hidden or locked.
    pub(crate) fn nothing_to_edit(&self) -> Option<&'static str> {
        if !self.selected_ids().is_empty() {
            None
        } else if self.listed_ids().is_empty() {
            Some("Select an object first")
        } else {
            Some("Show or unlock the object first")
        }
    }

    fn selected_material_id(&self) -> Option<u64> {
        self.active_material_id()
    }
    fn edit_material(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut Material)) {
        let Some(id) = self.selected_material_id() else {
            return;
        };
        let mut material = self.scene.material(id).unwrap().material.clone();
        edit(&mut material);
        if let Err(error) = material.validate() {
            self.status = error.to_string();
            return;
        }
        if self.scene.material(id).unwrap().material == material {
            return;
        }
        self.history.checkpoint(&self.scene);
        self.scene.material_mut(id).unwrap().material = material;
        self.mark_edited();
        self.status = "Material updated".into();
        self.invalidate(true, cx);
    }
    fn choose_texture(&mut self, slot: TextureSlot, cx: &mut Context<Self>) {
        if self.texture_loading {
            return;
        }
        let Some(id) = self.selected_material_id() else {
            return;
        };
        self.texture_request_id += 1;
        let request = self.texture_request_id;
        let epoch = self.project_epoch;
        let original = self.scene.material(id).unwrap().material.textures[slot as usize].clone();
        self.texture_loading = true;
        let receiver = crate::platform::prompt_for_paths(
            cx,
            PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some(format!("{} texture · PNG or JPEG", slot.label()).into()),
            },
        );
        cx.spawn(async move |this, cx| {
            let result = match receiver.await {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.into_iter().next() {
                        Some(
                            cx.background_executor()
                                .spawn(async move { supersolid_render::load_texture(&path) })
                                .await,
                        )
                    } else {
                        None
                    }
                }
                Ok(Err(error)) => Some(Err(error)),
                _ => None,
            };
            let _ = this.update(cx, |s, cx| {
                if s.texture_request_id != request {
                    return;
                }
                s.texture_loading = false;
                if s.project_epoch != epoch {
                    cx.notify();
                    return;
                }
                let Some(data) = s.scene.material(id) else {
                    cx.notify();
                    return;
                };
                if data.material.textures[slot as usize] != original {
                    cx.notify();
                    return;
                }
                match result {
                    Some(Ok(image)) => {
                        s.end_live_tool(cx);
                        let name = image.name.clone();
                        let mut candidate = s.scene.clone();
                        candidate.material_mut(id).unwrap().material.textures[slot as usize] =
                            Some(Arc::new(image));
                        match candidate.validate() {
                            Ok(()) => {
                                s.history.checkpoint(&s.scene);
                                s.scene = candidate;
                                s.mark_edited();
                                s.status = format!("{} texture · {name}", slot.label());
                                s.invalidate(true, cx);
                            }
                            Err(error) => s.status = format!("Texture: {error:#}"),
                        }
                    }
                    Some(Err(error)) => s.status = format!("Texture: {error:#}"),
                    None => {}
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
