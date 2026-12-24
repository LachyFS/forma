//! The tools of [`crate::tools`] on the running Studio: a [`ToolHost`] over
//! `supersolid::agent::StudioHandle`, the one asynchronous tool
//! (`render_viewport_png`, which waits for the GPU), and the agent call log.
//! The tools are registered before the Studio exists; calls made meanwhile
//! wait for it.
use crate::tools::{self, Effect, Mode, Selection, Shading, ToolHost, View};
use crate::webmcp;
use base64::Engine as _;
use futures::FutureExt as _;
use futures::channel::oneshot;
use gpui::{App, AsyncApp};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::time::Duration;
use supersolid::agent::{
    AgentCall, InteractionMode, NamedView, RenderMode, SelectionInfo, StudioHandle,
};
use supersolid_core::Scene;
use supersolid_core::ops::{Op, Outcome};

/// The running Studio, once it is up.
type Ready = (StudioHandle, AsyncApp);

thread_local! {
    /// Set by [`register`] until the Studio is up; see [`stopped`].
    static PENDING: RefCell<Option<oneshot::Sender<Ready>>> = const { RefCell::new(None) };
}

/// Register the tools with the page's WebMCP API and announce them, before
/// GPUI starts, so agents can list them as soon as the module runs. Calls
/// wait until [`ready`] hands over the Studio (or fail if it never comes).
pub fn register() {
    let (sender, receiver) = oneshot::channel::<Ready>();
    PENDING.with(|pending| *pending.borrow_mut() = Some(sender));
    let studio = receiver.shared();
    let handler: webmcp::Handler = std::rc::Rc::new(move |name, input| {
        let studio = studio.clone();
        Box::pin(async move {
            let (studio, app) = studio
                .await
                .map_err(|_| "Supersolid stopped before it was ready".to_owned())?;
            call(studio, &app, name, input).await
        })
    });
    // Direct calls first, so a page that hears the announcement can use them.
    webmcp::expose_direct_calls(handler.clone());
    match webmcp::register(handler) {
        Ok(registration) => {
            webmcp::announce(registration.as_ref());
            // The tools stay registered for the page's lifetime.
            std::mem::forget(registration);
        }
        Err(error) => {
            web_sys::console::error_2(
                &"Supersolid could not register its WebMCP tools:".into(),
                &error,
            );
            webmcp::announce(None);
        }
    }
}

/// The page could not start the Studio: fail every waiting and later call.
pub fn stopped() {
    PENDING.with(|pending| pending.borrow_mut().take());
}

/// Start answering tool calls with `studio`, and mirror the agent call log
/// as `supersolid:agent-call` events on `window`.
pub fn ready(studio: StudioHandle, cx: &mut App) {
    if let Some(pending) = PENDING.with(|pending| pending.borrow_mut().take()) {
        let _ = pending.send((studio, cx.to_async()));
    }
    let calls = studio.subscribe_agent_calls(cx);
    cx.spawn(async move |_| {
        while let Ok(call) = calls.recv().await {
            webmcp::dispatch_agent_call(&json!({
                "sequence": call.sequence,
                "tool": call.tool,
                "args": call.args,
                "ok": call.result.is_ok(),
                "result": match &call.result { Ok(text) | Err(text) => text },
                "mutated": call.mutated,
            }));
        }
    })
    .detach();
}

/// Run one tool and record it in the Studio's agent log.
async fn call(
    studio: StudioHandle,
    app: &AsyncApp,
    name: &'static str,
    input: Value,
) -> Result<Value, String> {
    let result = if name == "render_viewport_png" {
        render_viewport_png(studio, app, &input).await
    } else {
        app.update(|cx| {
            let mut host = StudioHost { studio, cx };
            tools::call(&mut host, name, &input).map_err(|error| error.0)
        })
    };
    let summary = match &result {
        Ok(output) => Ok(tools::summarize_output(name, output)),
        Err(message) => Err(message.clone()),
    };
    let mutated = result.as_ref().is_ok_and(|output| mutated(name, output));
    let record = AgentCall::new(name, tools::summarize_input(&input), summary, mutated);
    app.update(|cx| {
        let _ = studio.record_agent_call(cx, record);
    });
    result
}

/// Whether a successful call changed the document.
fn mutated(name: &str, output: &Value) -> bool {
    match name {
        "undo" | "redo" => output["changed"] == true,
        "run_batch" => output["dry_run"] != true,
        "new_scene" | "load_scene_json" | "import_gltf" => true,
        _ => {
            tools::tool(name).is_some_and(|tool| tool.effect != Effect::Read)
                && output.get("outcome").is_some_and(|outcome| {
                    outcome["changed"]
                        .as_array()
                        .is_none_or(|changed| !changed.is_empty())
                })
        }
    }
}

async fn render_viewport_png(
    studio: StudioHandle,
    app: &AsyncApp,
    input: &Value,
) -> Result<Value, String> {
    let request = tools::render_request(input).map_err(|error| error.0)?;
    let started = web_time::Instant::now();
    let timeout = Duration::from_millis(request.timeout_ms.into());
    let mut settled = false;
    loop {
        let status = app
            .update(|cx| studio.viewport_status(cx))
            .map_err(|error| format!("{error:#}"))?;
        if let Some(error) = &status.error {
            return Err(format!("The viewport cannot draw: {error}"));
        }
        let wanted = request.samples.map_or(status.target_samples, |samples| {
            samples.min(status.target_samples)
        });
        let drawn = status.samples > 0 && !status.cad_busy;
        if status.settled && !status.cad_busy
            || drawn && status.mode.progressive() && status.samples >= wanted
        {
            settled = true;
            break;
        }
        if started.elapsed() >= timeout {
            break;
        }
        app.background_executor()
            .timer(Duration::from_millis(50))
            .await;
    }
    let png = studio
        .viewport_png(app, request.max_size)
        .await
        .map_err(|error| format!("{error:#}"))?
        .ok_or("The viewport has not drawn a frame yet")?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(&png.png);
    Ok(json!({
        "image": format!("data:image/png;base64,{encoded}"),
        "width": png.width,
        "height": png.height,
        "mode": mode_name(png.mode),
        "samples": png.samples,
        "settled": settled,
        "bytes": png.png.len(),
    }))
}

fn mode_name(mode: RenderMode) -> &'static str {
    match mode {
        RenderMode::Wireframe => "wireframe",
        RenderMode::Solid => "solid",
        RenderMode::MaterialPreview => "material_preview",
        RenderMode::Rendered => "rendered",
    }
}

/// The Studio as the tools see it, for one synchronous call.
struct StudioHost<'a> {
    studio: StudioHandle,
    cx: &'a mut App,
}

fn message(error: anyhow::Error) -> String {
    format!("{error:#}")
}

fn selection(info: SelectionInfo) -> Selection {
    Selection {
        active: info.active,
        objects: info.objects,
        mode: info.mode.name(),
        components: info.components,
    }
}

impl ToolHost for StudioHost<'_> {
    fn read_scene(&mut self, read: &mut dyn FnMut(&Scene)) -> Result<(), String> {
        self.studio
            .read_scene(self.cx, |scene| read(scene))
            .map_err(message)
    }

    fn apply(&mut self, ops: &[Op]) -> Result<Vec<Outcome>, String> {
        self.studio.apply(self.cx, ops).map_err(message)
    }

    fn dry_run(&mut self, ops: &[Op]) -> Result<Vec<Outcome>, String> {
        self.studio.dry_run(self.cx, ops).map_err(message)
    }

    fn selection(&mut self) -> Result<Selection, String> {
        self.studio
            .selection(self.cx)
            .map(selection)
            .map_err(message)
    }

    fn select(&mut self, ids: &[u64], active: Option<u64>) -> Result<Selection, String> {
        self.studio
            .select(self.cx, ids, active)
            .map(selection)
            .map_err(message)
    }

    fn set_mode(&mut self, mode: Mode) -> Result<Selection, String> {
        let mode = match mode {
            Mode::Object => InteractionMode::Object,
            Mode::Face => InteractionMode::Face,
            Mode::Edge => InteractionMode::Edge,
            Mode::Vertex => InteractionMode::Vertex,
        };
        self.studio
            .set_mode(self.cx, mode)
            .map(selection)
            .map_err(message)
    }

    fn selected_faces(&mut self, object: u64) -> Result<Vec<usize>, String> {
        self.studio.selected_faces(self.cx, object).map_err(message)
    }

    fn select_faces(&mut self, object: u64, faces: &[usize]) -> Result<Selection, String> {
        self.studio
            .select_faces(self.cx, object, faces)
            .map(selection)
            .map_err(message)
    }

    fn undo(&mut self) -> Result<bool, String> {
        self.studio.undo(self.cx).map_err(message)
    }

    fn redo(&mut self) -> Result<bool, String> {
        self.studio.redo(self.cx).map_err(message)
    }

    fn history(&mut self) -> Result<(bool, bool), String> {
        self.studio.can_undo(self.cx).map_err(message)
    }

    fn frame_all(&mut self) -> Result<(), String> {
        self.studio.frame_all(self.cx).map_err(message)
    }

    fn set_view(
        &mut self,
        view: Option<View>,
        orthographic: Option<bool>,
        shading: Option<Shading>,
    ) -> Result<(), String> {
        let view = view.map(|view| match view {
            View::Front => NamedView::Front,
            View::Back => NamedView::Back,
            View::Left => NamedView::Left,
            View::Right => NamedView::Right,
            View::Top => NamedView::Top,
            View::Bottom => NamedView::Bottom,
            View::Perspective => NamedView::Perspective,
        });
        let shading = shading.map(|shading| match shading {
            Shading::Wireframe => RenderMode::Wireframe,
            Shading::Solid => RenderMode::Solid,
            Shading::MaterialPreview => RenderMode::MaterialPreview,
            Shading::Rendered => RenderMode::Rendered,
        });
        self.studio
            .set_view(self.cx, view, orthographic, shading)
            .map_err(message)
    }

    fn new_scene(&mut self, empty: bool) -> Result<(), String> {
        self.studio.new_scene(self.cx, empty).map_err(message)
    }

    fn load_scene(&mut self, bytes: &[u8], name: Option<&str>) -> Result<Vec<String>, String> {
        self.studio
            .load_scene(self.cx, bytes, name)
            .map_err(message)
    }

    fn commit(&mut self, scene: Scene, selected: &[u64], status: &str) -> Result<(), String> {
        self.studio
            .commit_scene(self.cx, scene, selected, status)
            .map_err(message)
    }

    fn save_scene(&mut self) -> Result<(String, Vec<u8>), String> {
        let name = self.studio.project_name(self.cx).map_err(message)?;
        let bytes = self.studio.save_scene(self.cx).map_err(message)?;
        Ok((name, bytes))
    }

    fn project_name(&mut self) -> Result<String, String> {
        self.studio.project_name(self.cx).map_err(message)
    }

    fn status(&mut self) -> Result<String, String> {
        self.studio.status(self.cx).map_err(message)
    }

    fn viewport(&mut self) -> Result<Value, String> {
        let status = self.studio.viewport_status(self.cx).map_err(message)?;
        Ok(json!({
            "mode": mode_name(status.mode),
            "samples": status.samples,
            "target_samples": status.target_samples,
            "settled": status.settled,
            "cad_busy": status.cad_busy,
            "width": status.width,
            "height": status.height,
            "render_ms": status.render_ms,
            "device": status.device,
            "error": status.error,
        }))
    }
}
