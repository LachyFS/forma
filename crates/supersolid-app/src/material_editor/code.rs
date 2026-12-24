//! The Code tab: the selected material's WGSL surface body, with `@ui`
//! sliders above it, a Problems list beside it, presets and live compile.
//!
//! Every edit is checked in the background (naga parse and validation of the
//! body inside the real surface wrapper) after a short pause. With Live on,
//! code that checks clean is applied at once; a burst of typing shares one
//! undo step. ⌘Return applies explicitly, Escape returns to the viewport.
//! Sliders write `Material::custom_params`, which reach the GPU as a
//! parameter block, so moving one never recompiles a shader.
use super::{ColorTarget, DEBOUNCE, surface_graph, swatch};
use crate::app::Studio;
use crate::code_editor::{CodeEditor, EditorEvent};
use crate::theme::Colors;
use crate::ui::assets::{Icon, icon};
use crate::ui::components::*;
use crate::ui::dock::{self, DockCommand, DockTab, pointer_capture};
use crate::ui::tokens::*;
use gpui::{prelude::*, *};
use std::collections::HashMap;
use std::time::Duration;
use std::{cell::RefCell, rc::Rc};
use supersolid_core::shader_code::{self, ParamKind, UiParam};
use supersolid_core::shader_graph::ShaderGraph;
use supersolid_core::{Material, ShaderKind, ShaderLanguage};
use supersolid_render::{ShaderDiagnostic, check_custom_wgsl};

/// Live applies closer together than this share one undo step.
const BURST: Duration = Duration::from_millis(2000);
/// Widths of a slider's and a colour's well in the `@ui` strip.
const PARAM_WIDTH: f32 = 112.;
const COLOR_PARAM_WIDTH: f32 = 96.;
/// The tallest the open Problems list grows before it scrolls.
const PROBLEMS_LIST_MAX: f32 = 132.;

pub(crate) struct CodeState {
    /// Apply code automatically once it checks clean.
    pub(crate) live: bool,
    /// The text last loaded from or applied to the material.
    pub(crate) loaded: String,
    /// The editor's text when `over` was taken.
    written: String,
    /// The shader the material had when that text was written. Live apply
    /// leaves a material alone that has another one by now: whoever undid,
    /// detached or edited it since had the last word. Apply still works.
    over: Option<Shader>,
    /// Unapplied text of materials the tab showed earlier, and the shader
    /// each was written over.
    drafts: HashMap<u64, (String, Option<Shader>)>,
    check_request: u64,
    pub(crate) checking: bool,
    /// The text the last finished check saw.
    checked: String,
    pub(crate) problems: Vec<ShaderDiagnostic>,
    /// `@ui` parameters of the editor's text.
    pub(crate) params: Vec<UiParam>,
    pub(crate) presets: Option<Point<Pixels>>,
    /// The Problems list under the editor is expanded.
    pub(crate) problems_open: bool,
    /// The parameter slider being dragged and whether its undo step is
    /// recorded.
    drag: Option<(usize, bool)>,
    sliders: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    burst: u64,
    /// The undo step the last live apply is in, while the burst lasts. Any
    /// step, undo or redo since then ends it.
    burst_step: Option<u64>,
    /// Apply again when the compile in flight finishes (live edits).
    reapply: bool,
    /// The preset picked last, until it is applied. Applying it resets the
    /// stored parameter values; applying anything else keeps them.
    preset: Option<&'static str>,
}

impl Default for CodeState {
    fn default() -> Self {
        Self {
            live: true,
            loaded: String::new(),
            written: String::new(),
            over: None,
            drafts: HashMap::new(),
            check_request: 0,
            checking: false,
            checked: String::new(),
            problems: Vec::new(),
            params: Vec::new(),
            presets: None,
            problems_open: false,
            drag: None,
            sliders: Rc::new(RefCell::new(HashMap::new())),
            burst: 0,
            burst_step: None,
            reapply: false,
            preset: None,
        }
    }
}

impl CodeState {
    /// Drop every draft, result and value of the project's materials, and
    /// outdate the checks still running. The tab's settings stay.
    fn forget_project(&mut self) {
        *self = Self {
            live: self.live,
            problems_open: self.problems_open,
            sliders: self.sliders.clone(),
            check_request: self.check_request + 1,
            burst: self.burst + 1,
            ..Self::default()
        };
    }
}

/// Typed code replaces the node graph; code the graph generates keeps it.
fn detach_stale_graph(material: &mut Material) {
    let generated = material
        .graph
        .as_ref()
        .and_then(|graph| graph.generate_wgsl().ok())
        .is_some_and(|code| code == material.custom_code);
    if !generated {
        material.graph = None;
    }
}

/// What shades a material, whatever its values.
#[derive(Clone)]
struct Shader {
    kind: ShaderKind,
    language: ShaderLanguage,
    code: String,
    graph: Option<ShaderGraph>,
}

impl Shader {
    fn of(material: &Material) -> Self {
        Self {
            kind: material.shader,
            language: material.custom_language,
            code: material.custom_code.clone(),
            graph: material.graph.clone(),
        }
    }

    /// Whether `material` still has this shader. Where the nodes of its
    /// graph sit does not count.
    fn is_in(&self, material: &Material) -> bool {
        self.kind == material.shader
            && self.language == material.custom_language
            && self.code == material.custom_code
            && (self.graph == material.graph
                || self.graph.as_ref().map(surface_graph)
                    == material.graph.as_ref().map(surface_graph))
    }
}

/// The code the tab shows for `material` under `language`.
fn shown_code(material: &Material, language: ShaderLanguage) -> String {
    let saved = &material.custom_code;
    if material.custom_language != language {
        if saved.is_empty() || *saved == material.custom_language.default_code() {
            return match language {
                ShaderLanguage::Wgsl => shader_code::WGSL_TEMPLATE.to_owned(),
                other => other.default_code().to_owned(),
            };
        }
        return saved.clone();
    }
    if material.shader != ShaderKind::Custom
        && (saved.is_empty() || *saved == language.default_code())
        && language == ShaderLanguage::Wgsl
    {
        return shader_code::WGSL_TEMPLATE.to_owned();
    }
    saved.clone()
}

impl Studio {
    fn code_language(&self) -> ShaderLanguage {
        self.renderer_backend.shader_language()
    }

    /// Create the editor if needed and keep it on the selected material.
    pub(crate) fn sync_code_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.authoring_material();
        let colors = self.theme_colors();
        let language = self.code_language();
        let editor = match &self.shader_editor {
            Some(editor) => editor.clone(),
            None => {
                let editor = cx.new(|cx| CodeEditor::new(String::new(), colors, cx));
                cx.subscribe_in(&editor, window, |s, _, event, window, cx| match event {
                    EditorEvent::Apply => s.execute(crate::app::Command::ApplyShader, window, cx),
                    EditorEvent::Cancel => {
                        // Escape closes what is on top first.
                        if !s.close_material_popovers(cx) {
                            window.focus(&s.focus, cx);
                        }
                        cx.notify();
                    }
                    EditorEvent::Changed => s.code_changed(cx),
                })
                .detach();
                self.shader_editor = Some(editor.clone());
                self.shader_target = None;
                editor
            }
        };
        if editor.read(cx).colors != colors {
            editor.update(cx, |editor, cx| {
                editor.colors = colors;
                cx.notify();
            });
        }
        let Some(target) = target else {
            return;
        };
        let Some(material) = self.authoring() else {
            return;
        };
        let current = shown_code(material, language);
        let mismatch = (material.custom_language != language
            && !material.custom_code.is_empty()
            && material.custom_code != material.custom_language.default_code())
        .then(|| {
            format!(
                "This renderer uses {}. Applying replaces the saved {} body.",
                language.label(),
                material.custom_language.label()
            )
        });
        let text = editor.read(cx).text.clone();
        if self.shader_target != Some(target) {
            let shader = Shader::of(material);
            let code = &mut self.material_editor.code;
            if let Some(previous) = self.shader_target
                && text != code.loaded
            {
                code.drafts.insert(previous, (text, code.over.take()));
            }
            let (text, over) = code
                .drafts
                .remove(&target)
                .unwrap_or_else(|| (current.clone(), Some(shader)));
            code.written = text.clone();
            code.over = over;
            code.loaded = current;
            code.burst_step = None;
            code.reapply = false;
            code.preset = None;
            self.shader_target = Some(target);
            self.shader_compiling = false;
            self.shader_request_id += 1;
            self.shader_message = mismatch;
            editor.update(cx, |editor, cx| editor.load(text, cx));
        } else if text == self.material_editor.code.loaded && current != text {
            // Undo, the graph or another panel changed the applied code.
            self.material_editor.code.loaded = current.clone();
            editor.update(cx, |editor, cx| editor.load(current, cx));
        }
    }

    /// Start the tab over for another project; see `reset_material_editor`.
    /// The next frame loads the code of the material that is selected then.
    pub(crate) fn reset_code_tab(&mut self) {
        self.material_editor.code.forget_project();
        self.shader_target = None;
        self.shader_compiling = false;
        self.shader_request_id += 1;
        self.shader_message = None;
    }

    /// What the editor holds was written over the shader the material has
    /// now, so live apply may put it there.
    fn write_over_current(&mut self) {
        let target = self.shader_target.and_then(|id| self.scene.material(id));
        self.material_editor.code.over = target.map(|data| Shader::of(&data.material));
    }

    /// The editor's text changed, or the tab opened: refresh parameters and
    /// check it shortly.
    fn code_changed(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = self.shader_editor.clone() else {
            return;
        };
        let text = editor.read(cx).text.clone();
        if self.material_editor.code.written != text {
            self.material_editor.code.written = text.clone();
            self.write_over_current();
        }
        let wgsl = self.code_language() == ShaderLanguage::Wgsl;
        // Parameters go by their place in the code, which may have moved.
        self.material_editor
            .color
            .take_if(|edit| matches!(edit.target, ColorTarget::Param(_)));
        let code = &mut self.material_editor.code;
        code.params = shader_code::parse_params(&text).0;
        code.check_request += 1;
        let request = code.check_request;
        if !wgsl {
            code.checking = false;
            code.problems.clear();
            cx.notify();
            return;
        }
        code.checking = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            let current = this
                .update(cx, |s, _| s.material_editor.code.check_request == request)
                .unwrap_or(false);
            if !current {
                return;
            }
            let checked = text.clone();
            let problems = cx
                .background_executor()
                .spawn(async move { check_custom_wgsl(&checked) })
                .await;
            let _ = this.update(cx, |s, cx| {
                if s.material_editor.code.check_request != request {
                    return;
                }
                let code = &mut s.material_editor.code;
                code.checking = false;
                code.checked = text.clone();
                code.problems = problems.clone();
                if let Some(editor) = &s.shader_editor {
                    editor.update(cx, |editor, cx| {
                        if editor.text == text {
                            editor.diagnostics = problems.clone();
                            cx.notify();
                        }
                    });
                }
                let clean = !problems.iter().any(|p| p.error);
                if clean && s.material_editor.code.live && s.code_needs_apply(&text) {
                    s.apply_code(true, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Whether applying `text` would change the selected material.
    fn code_needs_apply(&self, text: &str) -> bool {
        if text == self.material_editor.code.loaded {
            return false;
        }
        self.authoring().is_some_and(|m| {
            m.shader != ShaderKind::Custom
                || m.custom_code != text
                || m.custom_language != self.code_language()
        })
    }

    /// The text in the editor differs from the material's code. Without a
    /// target the text is left over from the last project.
    pub(crate) fn code_draft_pending(&self, cx: &App) -> bool {
        self.shader_target.is_some()
            && self.shader_editor.as_ref().is_some_and(|editor| {
                let text = &editor.read(cx).text;
                *text != self.material_editor.code.loaded
            })
    }

    /// Whether code was typed that is in no material yet: in the editor, or
    /// left behind when another material was selected. It is not part of the
    /// project, so saving does not keep it.
    pub(crate) fn has_unapplied_code(&self, cx: &App) -> bool {
        self.code_draft_pending(cx)
            || self
                .material_editor
                .code
                .drafts
                .keys()
                .any(|id| self.scene.material(*id).is_some())
    }

    pub(crate) fn code_editor_focused(&self, window: &Window, cx: &App) -> bool {
        self.shader_editor
            .as_ref()
            .is_some_and(|editor| editor.read(cx).focus.is_focused(window))
    }

    /// Show the Code tab with the editor focused (the old modal's command).
    pub(crate) fn open_code_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.execute_dock(DockCommand::Show("code"), window, cx);
    }

    /// Leave the Code tab: back to the viewport, closing the dock when the
    /// tab was all it showed.
    pub(crate) fn close_code_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dock = &mut self.panels.dock;
        if dock.open && dock.active == "code" && dock.split.is_none() {
            dock.open = false;
            self.invalidate(false, cx);
        }
        self.material_editor.code.presets = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Whether the text in the editor is newer than the shader of material
    /// `id`; see `CodeState::over`.
    fn code_is_newest(&self, id: u64) -> bool {
        let over = self.material_editor.code.over.as_ref();
        over.zip(self.scene.material(id))
            .is_some_and(|(over, data)| over.is_in(&data.material))
    }

    /// Compile the editor's code for every backend in the background and
    /// apply it to the material when it builds. `live` applies share an undo
    /// step with the live applies just before them, and never replace a
    /// shader that is newer than the code.
    pub(crate) fn apply_code(&mut self, live: bool, cx: &mut Context<Self>) {
        let Some(id) = self.shader_target else {
            return;
        };
        if self.authoring_material() != Some(id) {
            return;
        }
        if !live {
            self.write_over_current();
        }
        if self.shader_compiling {
            if live {
                self.material_editor.code.reapply = true;
            }
            return;
        }
        let Some(editor) = self.shader_editor.as_ref() else {
            return;
        };
        if !self.code_is_newest(id) {
            return;
        }
        let code = editor.read(cx).text.clone();
        let mut scene = self.scene.clone();
        let backend = self.renderer_backend;
        let language = backend.shader_language();
        let reset_params = self.material_editor.code.preset == Some(code.as_str());
        {
            let material = &mut scene.material_mut(id).unwrap().material;
            material.custom_code = code.clone();
            material.custom_language = language;
            material.shader = ShaderKind::Custom;
            detach_stale_graph(material);
            if reset_params {
                material.custom_params.clear();
            }
        }
        if let Err(error) = scene.validate() {
            self.shader_message = Some(format!("{error:#}"));
            cx.notify();
            return;
        }
        self.material_editor.code.reapply = false;
        self.shader_compiling = true;
        if !live {
            self.shader_message = Some("Compiling Preview and Rendered shaders…".into());
        }
        self.shader_request_id += 1;
        let request = self.shader_request_id;
        let epoch = self.project_epoch;
        let compile = crate::platform::validate_custom_shaders(cx, backend, scene);
        cx.spawn(async move |this, cx| {
            let result = compile.await;
            let _ = this.update(cx, |s, cx| {
                if s.shader_request_id != request || s.project_epoch != epoch {
                    return;
                }
                s.shader_compiling = false;
                let reapply = std::mem::take(&mut s.material_editor.code.reapply);
                if s.shader_editor
                    .as_ref()
                    .is_none_or(|editor| editor.read(cx).text != code)
                {
                    if live || reapply {
                        // Typing went on; the next check applies the newer text.
                        if reapply {
                            s.apply_code(true, cx);
                        }
                    } else {
                        s.shader_message = Some(
                            "Code changed during compilation. Apply again to compile this draft."
                                .into(),
                        );
                    }
                    cx.notify();
                    return;
                }
                // Values set while it compiled, such as a dragged slider's,
                // stay. Only another shader gets in the way of this one: the
                // code stays a draft then, for Apply or the next edit.
                if !s.code_is_newest(id) {
                    if !live {
                        s.shader_message =
                            Some("The material changed during compilation. Apply again.".into());
                    }
                    cx.notify();
                    return;
                }
                match result {
                    Ok(()) => {
                        let current = s.scene.material(id).map(|data| &data.material);
                        let changed = current.is_some_and(|current| {
                            current.shader != ShaderKind::Custom
                                || current.custom_code != code
                                || current.custom_language != language
                                || (reset_params && !current.custom_params.is_empty())
                        });
                        if changed {
                            s.end_live_tool(cx);
                            let step = s.material_editor.code.burst_step;
                            let record = !live || step != Some(s.history.version());
                            if record {
                                s.history.checkpoint(&s.scene);
                            }
                            let material = &mut s.scene.material_mut(id).unwrap().material;
                            material.custom_code = code.clone();
                            material.custom_language = language;
                            material.shader = ShaderKind::Custom;
                            detach_stale_graph(material);
                            if reset_params {
                                material.custom_params.clear();
                            }
                            s.mark_edited();
                            s.invalidate(true, cx);
                        }
                        let state = &mut s.material_editor.code;
                        state.loaded = code;
                        state.preset = None;
                        if live {
                            s.open_burst(cx);
                        } else {
                            s.material_editor.code.burst_step = None;
                        }
                        s.shader_message =
                            Some("Compiled and applied · Save the project to keep changes".into());
                        s.status = "Custom shader applied".into();
                    }
                    Err(error) => {
                        s.shader_message = Some(format!(
                            "Compilation failed. Current material retained.\n{error:#}"
                        ))
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Keep live applies within [`BURST`] of each other in one undo step.
    fn open_burst(&mut self, cx: &mut Context<Self>) {
        let code = &mut self.material_editor.code;
        code.burst_step = Some(self.history.version());
        code.burst += 1;
        let burst = code.burst;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(BURST).await;
            let _ = this.update(cx, |s, _| {
                if s.material_editor.code.burst == burst {
                    s.material_editor.code.burst_step = None;
                }
            });
        })
        .detach();
    }

    /// Store an `@ui` parameter's value. Parameters reach the GPU without a
    /// recompile. Returns whether the value changed, which is when `record`
    /// makes an undo step.
    pub(crate) fn set_param(
        &mut self,
        index: usize,
        values: Vec<f32>,
        record: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(id) = self.authoring_material() else {
            return false;
        };
        let Some(param) = self.material_editor.code.params.get(index).cloned() else {
            return false;
        };
        if values.len() != param.default.len() || values.iter().any(|v| !v.is_finite()) {
            return false;
        }
        let Some(data) = self.scene.material(id) else {
            return false;
        };
        if param.value(&data.material.custom_params) == values {
            return false;
        }
        if record {
            self.end_live_tool(cx);
            self.history.checkpoint(&self.scene);
        }
        let Some(data) = self.scene.material_mut(id) else {
            return false;
        };
        data.material.custom_params.insert(param.name, values);
        self.mark_edited();
        self.invalidate(true, cx);
        cx.notify();
        true
    }

    /// Put every `@ui` parameter back to its default, as one undo step.
    pub(crate) fn reset_params(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.authoring_material() else {
            return;
        };
        if self
            .scene
            .material(id)
            .is_none_or(|data| data.material.custom_params.is_empty())
        {
            return;
        }
        self.end_live_tool(cx);
        self.history.checkpoint(&self.scene);
        if let Some(data) = self.scene.material_mut(id) {
            data.material.custom_params.clear();
        }
        self.mark_edited();
        self.status = "Shader parameters reset".into();
        self.invalidate(true, cx);
    }

    fn param_value(&self, param: &UiParam) -> Vec<f32> {
        self.authoring()
            .map_or_else(|| param.default.clone(), |m| param.value(&m.custom_params))
    }

    fn choose_preset(&mut self, code: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.material_editor.code.presets = None;
        if self.material_editor.code.loaded == code {
            // Nothing to compile when the preset is already applied.
            self.material_editor.code.preset = None;
            self.reset_params(cx);
        } else {
            self.material_editor.code.preset = Some(code);
        }
        if let Some(editor) = self.shader_editor.clone() {
            editor.update(cx, |editor, cx| editor.set_text(code, cx));
            let focus = editor.read(cx).focus.clone();
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    fn goto_problem(
        &mut self,
        line: u32,
        column: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = self.shader_editor.clone() {
            editor.update(cx, |editor, cx| editor.goto(line.max(1), column.max(1), cx));
            let focus = editor.read(cx).focus.clone();
            window.focus(&focus, cx);
        }
    }

    fn slider_value(&self, index: usize, position: Point<Pixels>) -> Option<f32> {
        let param = self.material_editor.code.params.get(index)?;
        let bounds = *self.material_editor.code.sliders.borrow().get(&index)?;
        let width = f32::from(bounds.size.width).max(1.);
        let t = (f32::from(position.x - bounds.left()) / width).clamp(0., 1.);
        let mut value = param.min + (param.max - param.min) * t;
        if param.kind == ParamKind::Int {
            value = value.round();
        }
        Some(value)
    }
}

fn slider_moved(s: &mut Studio, position: Point<Pixels>, _: Modifiers, cx: &mut Context<Studio>) {
    let Some((index, recorded)) = s.material_editor.code.drag else {
        return;
    };
    if let Some(value) = s.slider_value(index, position) {
        let changed = s.set_param(index, vec![value], !recorded, cx);
        s.material_editor.code.drag = Some((index, recorded || changed));
    }
}

fn slider_released(
    s: &mut Studio,
    _: Point<Pixels>,
    _: Modifiers,
    _: &mut Window,
    cx: &mut Context<Studio>,
) {
    s.material_editor.code.drag = None;
    cx.notify();
}

pub(crate) fn tab() -> DockTab {
    DockTab {
        id: "code",
        label: "Code",
        icon: Icon::Code,
        content,
        toolbar: Some(toolbar),
        shown: Some(shown),
    }
}

fn shown(s: &mut Studio, window: &mut Window, cx: &mut Context<Studio>) {
    s.sync_code_tab(window, cx);
    if let Some(editor) = &s.shader_editor {
        let focus = editor.read(cx).focus.clone();
        window.focus(&focus, cx);
    }
    // Check what the tab now shows.
    s.code_changed(cx);
}

/// The tab's state for the status pill and the Apply button.
fn status(t: Colors, s: &Studio, cx: &App) -> (u32, SharedString, Option<String>) {
    let code = &s.material_editor.code;
    let errors = code.problems.iter().filter(|p| p.error).count();
    let warnings = code.problems.len() - errors;
    let draft = s.code_draft_pending(cx);
    let gpu_error = s
        .frame
        .as_ref()
        .and_then(|frame| frame.shader_error.clone());
    if s.shader_compiling {
        (t.text_muted, "Compiling…".into(), None)
    } else if code.checking {
        (t.text_muted, "Checking…".into(), None)
    } else if errors > 0 {
        let label = if errors == 1 {
            "1 error".to_string()
        } else {
            format!("{errors} errors")
        };
        (
            t.danger,
            label.into(),
            code.problems.first().map(|p| p.message.clone()),
        )
    } else if draft {
        (
            t.warning,
            "Not applied".into(),
            Some("⌘Return applies the code".into()),
        )
    } else if gpu_error.is_some() {
        (t.danger, "Renderer error".into(), gpu_error)
    } else if warnings > 0 {
        (
            t.warning,
            format!("Applied · {warnings} warnings").into(),
            None,
        )
    } else {
        (t.success, "Applied".into(), None)
    }
}

fn toolbar(t: Colors, s: &Studio, _: &Window, cx: &mut Context<Studio>) -> AnyElement {
    if s.authoring().is_none() || s.shader_editor.is_none() {
        return div().into_any_element();
    }
    let name = s
        .authoring_material()
        .and_then(|id| s.scene.material(id))
        .map(|data| data.name.clone())
        .unwrap_or_default();
    let (ink, text, detail) = status(t, s, cx);
    let live = s.material_editor.code.live;
    let wgsl = s.code_language() == ShaderLanguage::Wgsl;
    let errors = s.material_editor.code.problems.iter().any(|p| p.error);
    let waiting = s.code_draft_pending(cx)
        && !errors
        && !s.material_editor.code.checking
        && !s.shader_compiling;
    let first = s
        .material_editor
        .code
        .problems
        .first()
        .map(|p| (p.line, p.column));
    // Which material the code writes, so an edit never lands on the wrong
    // one after the selection changes.
    let target = row()
        .id("code-target")
        .flex_shrink_0()
        .max_w(px(180.))
        .h(px(H_SM))
        .px(px(SP_1_5))
        .gap(px(SP_1_5))
        .text_size(px(TEXT_MD))
        .text_color(rgb(t.text_muted))
        .child(icon(Icon::Material, ICON_SM, t.text_faint))
        .child(
            div()
                .min_w(px(0.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .font_weight(WEIGHT_MEDIUM)
                .text_color(rgb(t.text))
                .child(SharedString::from(name.clone())),
        )
        .tooltip(tip_detail(
            t,
            format!("Editing {name}"),
            "The selected object's material. Select another object to edit its code.",
            None,
        ));
    // Status as text, not a control; with a problem it is a link that
    // names the line and jumps there (the Problems bar lists them all).
    let link_text: SharedString = match first {
        Some((line, _)) => format!("{text} · line {line}").into(),
        None => text,
    };
    let pill = dock::status_text(t, ink, link_text)
        .id("code-status")
        .when_some(detail, |d, detail| {
            d.tooltip(tip_detail(
                t,
                detail,
                if first.is_some() {
                    "Click to jump to the line · F8 steps through problems"
                } else {
                    ""
                },
                None,
            ))
        })
        .when_some(first, |d, (line, column)| {
            d.cursor_pointer()
                .hover(|d| d.underline())
                .on_click(cx.listener(move |s, _, window, cx| {
                    cx.stop_propagation();
                    s.goto_problem(line, column, window, cx);
                }))
        });
    row()
        .gap(px(SP_2))
        .child(target)
        .child(vrule(t, 16.))
        .child(pill)
        .when(wgsl, |d| {
            d.child(
                row()
                    .id("code-live")
                    .h(px(H_SM))
                    .px(px(SP_1_5))
                    .gap(px(SP_1_5))
                    .rounded(px(R_SM))
                    .cursor_pointer()
                    .hover(|d| d.bg(rgb(t.control_hover)))
                    .text_size(px(TEXT_MD))
                    .text_color(rgb(t.text_muted))
                    .child(switch(t, live))
                    .child("Live apply")
                    .tooltip(tip_detail(
                        t,
                        "Live apply",
                        "On: the material updates each time the code checks clean, a moment after you stop typing. Off: nothing changes until you press Apply.",
                        None,
                    ))
                    .on_click(cx.listener(|s, _, _, cx| {
                        cx.stop_propagation();
                        let code = &mut s.material_editor.code;
                        code.live = !code.live;
                        let text = code.checked.clone();
                        let clean = !code.problems.iter().any(|p| p.error);
                        if code.live
                            && clean
                            && s.shader_editor
                                .as_ref()
                                .is_some_and(|e| e.read(cx).text == text)
                            && s.code_needs_apply(&text)
                        {
                            s.write_over_current();
                            s.apply_code(true, cx);
                        }
                        cx.notify();
                    })),
            )
        })
        .child(
            button(
                t,
                "code-presets",
                "Presets",
                Some(Icon::ChevronDown),
                Tone::Ghost,
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|s, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let code = &mut s.material_editor.code;
                    code.presets = if code.presets.is_some() {
                        None
                    } else {
                        Some(event.position)
                    };
                    cx.notify();
                }),
            ),
        )
        // Live applies by itself, so Apply shows only when it is off, or
        // when live apply left the code waiting: then it is the tab's one
        // commit, filled, unless the code has an error and Apply could only
        // report it again.
        .when(!live || !wgsl || waiting, |d| {
            let tone = if errors { Tone::Secondary } else { Tone::Primary };
            let apply = button(t, "code-apply", "Apply", Some(Icon::Check), tone).child(
                div()
                    .text_size(px(TEXT_SM))
                    .text_color(if errors {
                        rgb(t.text_faint).into()
                    } else {
                        tint(t.on_accent, 0.7)
                    })
                    .child(crate::platform_shortcut("⌘↩", "Ctrl ↩")),
            );
            d.child(if errors {
                disabled(apply)
                    .tooltip(tip_detail(
                        t,
                        "Fix the error to apply",
                        "The viewport keeps the last code that compiled until this one does.",
                        None,
                    ))
                    .into_any_element()
            } else {
                apply
                    .tooltip(tip(
                        t,
                        "Compile and apply",
                        Some(crate::platform_shortcut("⌘ Return", "Ctrl Enter")),
                    ))
                    .on_click(cx.listener(|s, _, window, cx| {
                        cx.stop_propagation();
                        s.execute(crate::app::Command::ApplyShader, window, cx);
                    }))
                    .into_any_element()
            })
        })
        .into_any_element()
}

/// While the code has an error, the viewport keeps the last build that
/// compiled: a small badge says so (the code tab itself lists the error),
/// and jumps to the error on click.
pub(crate) fn stale_build_pill(
    t: Colors,
    s: &Studio,
    inset: f32,
    cx: &mut Context<Studio>,
) -> Option<impl IntoElement> {
    if !s.panels.dock.shows("code") || s.authoring().is_none() {
        return None;
    }
    let code = &s.material_editor.code;
    let errors: Vec<&ShaderDiagnostic> = code.problems.iter().filter(|p| p.error).collect();
    let first = errors.first()?;
    let (line, column) = (first.line, first.column);
    let narrow = f32::from(s.bounds.get().size.width) < 1080.;
    let top = inset + if narrow { H_LG + SP_2 } else { 0. };
    let count = if errors.len() == 1 {
        "1 error".to_owned()
    } else {
        format!("{} errors", errors.len())
    };
    Some(
        row()
            .absolute()
            .top(px(top + SP_1))
            .left_0()
            .right_0()
            .justify_center()
            .child(
                hud(t)
                    .id("code-stale-build")
                    .h(px(H_SM - 2.))
                    .px(px(SP_2))
                    .gap(px(SP_1))
                    .rounded_full()
                    .border_color(tint(t.warning, 0.45))
                    .cursor_pointer()
                    .text_size(px(TEXT_SM))
                    .font_weight(WEIGHT_MEDIUM)
                    .text_color(rgb(t.text_muted))
                    .child(icon(Icon::Warning, ICON_SM - 2., t.warning))
                    .child("Last valid build")
                    .tooltip(tip_detail(
                        t,
                        "Showing the last code that compiled",
                        format!("{count} on line {line}. Click to jump to it; the view updates once the code compiles."),
                        None,
                    ))
                    .on_click(cx.listener(move |s, _, window, cx| {
                        cx.stop_propagation();
                        s.goto_problem(line, column, window, cx);
                    })),
            ),
    )
}

fn content(t: Colors, s: &Studio, window: &Window, cx: &mut Context<Studio>) -> AnyElement {
    let Some(material) = s.authoring() else {
        return dock::empty(
            t,
            Icon::Code,
            "No material selected",
            "Select an object to write its material's surface code in WGSL.",
        )
        .into_any_element();
    };
    let Some(editor) = s.shader_editor.clone() else {
        return div().size_full().bg(rgb(t.sunken)).into_any_element();
    };
    let mut body = col()
        .id("code-tab")
        .size_full()
        .bg(rgb(t.sunken))
        .font_family(FONT_UI)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|s, _, _, cx| {
                if s.material_editor.code.presets.take().is_some() {
                    cx.notify();
                }
            }),
        );
    if material.code_from_graph() {
        body = body.child(
            row()
                .flex_shrink_0()
                .h(px(H_LG))
                .px(px(SP_3))
                .gap(px(SP_2))
                .bg(tint(t.accent, 0.08))
                .border_b_1()
                .border_color(rgb(t.hairline))
                .text_size(px(TEXT_MD))
                .text_color(rgb(t.text_muted))
                .child(icon(Icon::Info, ICON_SM, t.accent_text))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child("Generated from the node graph. Applying edits here replaces the graph; undo brings it back."),
                )
                .child(
                    button(t, "code-open-nodes", "Open nodes", Some(Icon::Material), Tone::Ghost)
                        .on_click(cx.listener(|s, _, window, cx| {
                            cx.stop_propagation();
                            s.execute(
                                crate::app::Command::Dock(DockCommand::Show("nodes")),
                                window,
                                cx,
                            );
                        })),
                ),
        );
    }
    if !s.material_editor.code.params.is_empty() {
        body = body.child(params_strip(t, s, cx));
    }
    body = body
        .child(
            div()
                .flex()
                .flex_1()
                .min_h(px(0.))
                .w_full()
                .overflow_hidden()
                .child(editor),
        )
        .child(problems(t, s, cx));
    if let Some(at) = s.material_editor.code.presets {
        body = body.child(presets_menu(t, at, window, cx));
    }
    if s.material_editor.code.drag.is_some() {
        body = body.child(pointer_capture(cx, slider_moved, slider_released));
    }
    body.children(super::color_popover(t, s, window, cx))
        .into_any_element()
}

fn params_strip(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> impl IntoElement {
    let code = &s.material_editor.code;
    let mut strip = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .flex_shrink_0()
        .w_full()
        .px(px(SP_3))
        .py(px(SP_1_5))
        .gap_x(px(SP_3))
        .gap_y(px(SP_1))
        .bg(rgb(t.surface))
        .border_b_1()
        .border_color(rgb(t.hairline))
        .text_size(px(TEXT_MD));
    for (index, param) in code.params.iter().enumerate() {
        let value = s.param_value(param);
        let label = param.label();
        // The label as wide as its text, then a fixed well, so short
        // names do not leave gaps.
        let width = if param.kind == ParamKind::Color {
            COLOR_PARAM_WIDTH
        } else {
            PARAM_WIDTH
        };
        let mut item = row().h(px(H_SM)).gap(px(SP_1_5)).child(
            div()
                .max_w(px(120.))
                .flex_shrink_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_color(rgb(t.text_muted))
                .child(label),
        );
        item = match param.kind {
            ParamKind::Float | ParamKind::Int => {
                let v = value.first().copied().unwrap_or(0.);
                let share = if param.max > param.min {
                    ((v - param.min) / (param.max - param.min)).clamp(0., 1.)
                } else {
                    0.
                };
                let sliders = code.sliders.clone();
                // The inspector's format: trailing zeros trimmed.
                let text = if param.kind == ParamKind::Int {
                    format!("{v:.0}")
                } else {
                    crate::props::with_unit(v, 3, "")
                };
                let active = code.drag.is_some_and(|(i, _)| i == index);
                item.child(
                    // The inspector's field: a 24 px well, the value right
                    // aligned, a fill bar for where it sits in its range.
                    div()
                        .id(("code-param", index))
                        .relative()
                        .w(px(width))
                        .h(px(H_SM))
                        .rounded(px(R_SM))
                        .bg(rgb(t.field))
                        .border_1()
                        .border_color(if active {
                            rgb(t.focus).into()
                        } else {
                            field_edge(t)
                        })
                        .hover(move |d| d.bg(rgb(t.field_hover)))
                        .overflow_hidden()
                        .cursor(CursorStyle::ResizeLeftRight)
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left_0()
                                .w(relative(share))
                                .bg(rgb(t.accent_soft)),
                        )
                        .child(
                            canvas(
                                move |bounds, _, _| {
                                    sliders.borrow_mut().insert(index, bounds);
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .size_full(),
                        )
                        .child(
                            row()
                                .absolute()
                                .inset_0()
                                .px(px(SP_2))
                                .justify_end()
                                .text_size(px(TEXT_MD))
                                .text_color(rgb(t.text))
                                .tabular()
                                .child(typeset_minus(&text)),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |s, event: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                s.material_editor.code.drag = Some((index, false));
                                slider_moved(s, event.position, event.modifiers, cx);
                                cx.notify();
                            }),
                        ),
                )
            }
            ParamKind::Bool => {
                let on = value.first().is_some_and(|v| *v > 0.5);
                item.child(
                    div()
                        .id(("code-param", index))
                        .cursor_pointer()
                        .child(switch(t, on))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            cx.stop_propagation();
                            s.set_param(index, vec![if on { 0. } else { 1. }], true, cx);
                        })),
                )
            }
            ParamKind::Color => {
                let color = [
                    value.first().copied().unwrap_or(0.),
                    value.get(1).copied().unwrap_or(0.),
                    value.get(2).copied().unwrap_or(0.),
                ];
                let open = s
                    .material_editor
                    .color
                    .as_ref()
                    .is_some_and(|c| c.target == ColorTarget::Param(index));
                // A chip and the hex value in the same 24 px well.
                let hex_text = format!("#{:06X}", swatch(color));
                item.child(
                    row()
                        .id(("code-param", index))
                        .w(px(width))
                        .h(px(H_SM))
                        .px(px(SP_1))
                        .gap(px(SP_1_5))
                        .rounded(px(R_SM))
                        .bg(rgb(t.field))
                        .border_1()
                        .border_color(if open {
                            rgb(t.focus).into()
                        } else {
                            field_edge(t)
                        })
                        .hover(move |d| d.bg(rgb(t.field_hover)))
                        .child(
                            div()
                                .size(px(16.))
                                .flex_shrink_0()
                                .rounded(px(R_XS))
                                .border_1()
                                .border_color(tint(0x000000, 0.35))
                                .bg(rgb(swatch(color))),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(TEXT_MD))
                                .text_color(rgb(t.text))
                                .tabular()
                                .child(hex_text),
                        )
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |s, event: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                if s.material_editor
                                    .color
                                    .as_ref()
                                    .is_some_and(|c| c.target == ColorTarget::Param(index))
                                {
                                    s.material_editor.color = None;
                                    cx.notify();
                                } else {
                                    s.open_color(
                                        ColorTarget::Param(index),
                                        event.position + point(px(-60.), px(16.)),
                                        cx,
                                    );
                                }
                            }),
                        ),
                )
            }
        };
        strip = strip.child(item);
    }
    strip
}

/// The Problems bar under the editor: one line with the first problem,
/// opening into the full list. Messages also show at the end of their line
/// in the editor, so the list stays closed until it is needed.
fn problems(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> impl IntoElement {
    let code = &s.material_editor.code;
    let gpu_error = s
        .frame
        .as_ref()
        .and_then(|frame| frame.shader_error.clone())
        .filter(|_| !s.code_draft_pending(cx));
    let count = code.problems.len() + usize::from(gpu_error.is_some());
    let errors =
        code.problems.iter().filter(|p| p.error).count() + usize::from(gpu_error.is_some());
    let open = code.problems_open && count > 0;
    let lines = s
        .shader_editor
        .as_ref()
        .map_or(0, |e| e.read(cx).text.lines().count());
    let first = code.problems.first();
    let summary: AnyElement = match (first, &gpu_error) {
        (Some(problem), _) => {
            let (line, column) = (problem.line, problem.column);
            row()
                .id("code-problem-first")
                .flex_1()
                .min_w(px(0.))
                .h_full()
                .gap(px(SP_2))
                .cursor_pointer()
                .child(icon(
                    if problem.error {
                        Icon::Error
                    } else {
                        Icon::Warning
                    },
                    ICON_SM,
                    if problem.error { t.danger } else { t.warning },
                ))
                .child(
                    div()
                        .min_w(px(0.))
                        .truncate()
                        .text_color(rgb(t.text))
                        .child(
                            problem
                                .message
                                .lines()
                                .next()
                                .unwrap_or_default()
                                .to_owned(),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(TEXT_SM))
                        .text_color(rgb(t.accent_text))
                        .tabular()
                        .child(format!("Line {line}, column {column}")),
                )
                .on_click(cx.listener(move |s, _, window, cx| {
                    cx.stop_propagation();
                    s.goto_problem(line, column, window, cx);
                }))
                .into_any_element()
        }
        (None, Some(error)) => row()
            .flex_1()
            .min_w(px(0.))
            .gap(px(SP_2))
            .child(icon(Icon::Error, ICON_SM, t.danger))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .text_color(rgb(t.text))
                    .child(error.lines().next().unwrap_or_default().to_owned()),
            )
            .into_any_element(),
        (None, None) => row()
            .flex_1()
            .min_w(px(0.))
            .gap(px(SP_2))
            .text_color(rgb(t.text_muted))
            .child(icon(
                if code.checking {
                    Icon::Info
                } else {
                    Icon::Success
                },
                ICON_SM,
                if code.checking {
                    t.text_faint
                } else {
                    t.success
                },
            ))
            .child(if code.checking {
                "Checking".to_string()
            } else {
                format!(
                    "No problems · {lines} lines, {} parameters",
                    code.params.len()
                )
            })
            .into_any_element(),
    };
    let header = row()
        .id("code-problems-bar")
        .h(px(H_MD + 2.))
        .flex_shrink_0()
        .px(px(SP_3))
        .gap(px(SP_3))
        .text_size(px(TEXT_MD))
        .child(
            row()
                .id("code-problems-toggle")
                .flex_shrink_0()
                .h(px(H_SM))
                .px(px(SP_1))
                .gap(px(SP_1_5))
                .rounded(px(R_SM))
                .when(count > 0, |d| {
                    d.cursor_pointer()
                        .hover(|d| d.bg(rgb(t.control_hover)))
                        .on_click(cx.listener(|s, _, _, cx| {
                            cx.stop_propagation();
                            let code = &mut s.material_editor.code;
                            code.problems_open = !code.problems_open;
                            cx.notify();
                        }))
                })
                .child(icon(
                    if open {
                        Icon::ChevronDown
                    } else {
                        Icon::ChevronRight
                    },
                    ICON_SM,
                    if count > 0 {
                        t.text_muted
                    } else {
                        t.text_faint
                    },
                ))
                .child(
                    div()
                        .font_weight(WEIGHT_SEMIBOLD)
                        .text_color(rgb(t.text))
                        .child("Problems"),
                )
                .when(count > 0, |d| {
                    d.child(
                        div()
                            .px(px(SP_1_5))
                            .rounded_full()
                            .bg(tint(if errors > 0 { t.danger } else { t.warning }, 0.16))
                            .text_size(px(TEXT_SM))
                            .text_color(rgb(if errors > 0 { t.danger } else { t.warning }))
                            .tabular()
                            .child(count.to_string()),
                    )
                }),
        )
        .child(summary);
    let mut list = col()
        .id("code-problems-list")
        .max_h(px(PROBLEMS_LIST_MAX))
        .overflow_y_scroll()
        .px(px(SP_2))
        .pb(px(SP_2))
        .gap(px(2.));
    if open {
        for (index, problem) in code.problems.iter().enumerate() {
            let (line, column) = (problem.line, problem.column);
            list = list.child(
                row()
                    .id(("code-problem", index))
                    .gap(px(SP_2))
                    .px(px(SP_2))
                    .h(px(H_SM))
                    .rounded(px(R_SM))
                    .cursor_pointer()
                    .hover(|d| d.bg(rgb(t.control_hover)))
                    .text_size(px(TEXT_MD))
                    .child(icon(
                        if problem.error {
                            Icon::Error
                        } else {
                            Icon::Warning
                        },
                        ICON_SM,
                        if problem.error { t.danger } else { t.warning },
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_color(rgb(t.text))
                            .child(
                                problem
                                    .message
                                    .lines()
                                    .next()
                                    .unwrap_or_default()
                                    .to_owned(),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(TEXT_SM))
                            .text_color(rgb(t.text_faint))
                            .tabular()
                            .child(format!("{line}:{column}")),
                    )
                    .on_click(cx.listener(move |s, _, window, cx| {
                        cx.stop_propagation();
                        s.goto_problem(line, column, window, cx);
                    })),
            );
        }
        if let Some(error) = gpu_error.clone() {
            list = list.child(
                row()
                    .gap(px(SP_2))
                    .px(px(SP_2))
                    .py(px(SP_1))
                    .text_size(px(TEXT_MD))
                    .child(icon(Icon::Error, ICON_SM, t.danger))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_color(rgb(t.text))
                            .child(error),
                    ),
            );
        }
    }
    let message = s
        .shader_message
        .clone()
        .filter(|m| !m.starts_with("Compiled and applied"))
        .filter(|_| open);
    col()
        .w_full()
        .flex_shrink_0()
        .bg(rgb(t.surface))
        .border_t_1()
        .border_color(rgb(t.hairline))
        .child(header)
        .when(open, |d| d.child(list))
        .when_some(message, |d, message| {
            d.child(
                div()
                    .flex_shrink_0()
                    .mx(px(SP_3))
                    .mb(px(SP_2))
                    .text_size(px(TEXT_SM))
                    .line_height(px(15.))
                    .text_color(rgb(t.text_muted))
                    .child(message),
            )
        })
}

fn presets_menu(
    t: Colors,
    at: Point<Pixels>,
    window: &Window,
    cx: &mut Context<Studio>,
) -> impl IntoElement {
    let mut card = popover(t)
        .id("code-presets-menu")
        .w(px(300.))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    let template = std::iter::once((
        "Template",
        "Contract summary and two parameters",
        shader_code::WGSL_TEMPLATE,
    ));
    let presets = shader_code::PRESETS
        .iter()
        .map(|p| (p.name, p.description, p.code));
    for (index, (name, description, code)) in template.chain(presets).enumerate() {
        card = card.child(
            col()
                .id(("code-preset", index))
                .px(px(SP_2))
                .py(px(SP_1_5))
                .gap(px(1.))
                .rounded(px(R_SM))
                .cursor_pointer()
                .hover(|d| d.bg(rgb(t.control_hover)))
                .child(
                    div()
                        .text_size(px(TEXT_MD))
                        .font_weight(WEIGHT_MEDIUM)
                        .text_color(rgb(t.text))
                        .child(name),
                )
                .child(
                    div()
                        .text_size(px(TEXT_SM))
                        .text_color(rgb(t.text_faint))
                        .child(description),
                )
                .on_click(cx.listener(move |s, _, window, cx| {
                    cx.stop_propagation();
                    s.choose_preset(code, window, cx);
                })),
        );
    }
    let size = window.viewport_size();
    deferred(
        anchored().position(point(px(0.), px(0.))).child(
            div()
                .w(size.width)
                .h(size.height)
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|s, _, _, cx| {
                        cx.stop_propagation();
                        s.material_editor.code.presets = None;
                        cx.notify();
                    }),
                )
                .child(
                    anchored()
                        .position(at + point(px(0.), px(14.)))
                        .anchor(Anchor::TopRight)
                        .snap_to_window_with_margin(px(SP_2))
                        .child(card),
                ),
        ),
    )
    .with_priority(2)
}

#[cfg(test)]
mod studio_tests;

#[cfg(test)]
mod tests {
    use super::shown_code;
    use supersolid_core::{Material, ShaderKind, ShaderLanguage, shader_code};

    #[test]
    fn plain_materials_open_on_the_template() {
        let material = Material::default();
        assert_eq!(
            shown_code(&material, ShaderLanguage::Wgsl),
            shader_code::WGSL_TEMPLATE
        );
        let mut custom = Material {
            shader: ShaderKind::Custom,
            custom_language: ShaderLanguage::Wgsl,
            ..Material::default()
        };
        custom.custom_code = "surface.roughness = 0.5;\n".into();
        assert_eq!(
            shown_code(&custom, ShaderLanguage::Wgsl),
            "surface.roughness = 0.5;\n"
        );
    }
}
