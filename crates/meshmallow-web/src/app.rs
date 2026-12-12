//! The browser proof: one GPUI 0.3 window with a header, a scene outline,
//! a status bar and a canvas painting the shared studio scene. Its CAD part
//! regenerates in WebAssembly through the in-process CAD host, and its
//! scene answers WebMCP tool calls. The real Studio replaces [`mount`].
use crate::preview::{self, Facet};
use crate::tools::{self, ToolContext};
use crate::webmcp;
use futures::StreamExt as _;
use glam::Vec2;
use gpui::{
    App, Bounds, Context, FontWeight, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    PathBuilder, Pixels, Point, Rgba, ScrollEvent, SharedString, Window, WindowOptions, canvas,
    div, point, prelude::*, px, rgb,
};
use meshmallow_cad::{CadBackend, HostEvent};
use meshmallow_core::{Camera, Scene, studio};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

// Meshmallow's dark theme (crates/meshmallow-app/src/theme.rs).
const CANVAS: u32 = 0x131416;
const SURFACE: u32 = 0x1b1c1f;
const RAISED: u32 = 0x222326;
const HAIRLINE: u32 = 0x26272b;
const BORDER: u32 = 0x303237;
const TEXT: u32 = 0xe8e9ec;
const TEXT_MUTED: u32 = 0xabadb4;
const TEXT_FAINT: u32 = 0x8b8e96;
const ACCENT: u32 = 0x6ccfb2;
const ACCENT_SOFT: u32 = 0x213a33;
const ACCENT_BORDER: u32 = 0x3b6d5f;
const ON_ACCENT: u32 = 0x0c201a;

/// Open the proof window. This is the one call the integrator swaps for
/// the real Studio once the app crate is on GPUI 0.3.
pub fn mount(cx: &mut App) {
    crate::fonts::register(cx);
    cx.open_window(WindowOptions::default(), |window, cx| {
        let view = cx.new(|cx| Proof::new(window, cx));
        // Tools reach the scene through the view, on the app's own thread.
        let app = cx.to_async();
        let weak = view.downgrade();
        let handler: webmcp::Handler = Rc::new(move |name, input| {
            let mut app = app.clone();
            weak.update(&mut app, |proof, _| {
                tools::call(
                    name,
                    &input,
                    &ToolContext {
                        scene: &proof.scene,
                    },
                )
            })
            .map_err(|_| "Meshmallow is no longer running".to_owned())?
            .map_err(|error| error.to_string())
        });
        let registration = webmcp::register(handler).unwrap_or_else(|error| {
            web_sys::console::warn_2(&"WebMCP registration failed:".into(), &error);
            None
        });
        webmcp::announce(registration.as_ref());
        view.update(cx, |proof, cx| {
            proof.webmcp = registration;
            cx.notify();
        });
        view
    })
    .detach_and_log_err(cx);
}

struct Proof {
    scene: Rc<Scene>,
    camera: Camera,
    /// Bumped whenever `scene` changes, to invalidate the preview.
    revision: u64,
    preview: Rc<RefCell<PreviewCache>>,
    cad: Option<Box<dyn CadBackend>>,
    status: SharedString,
    drag: Option<Point<Pixels>>,
    webmcp: Option<webmcp::Registration>,
    gpu: Option<SharedString>,
}

impl Proof {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let scene = studio::studio_scene();
        let camera = scene.camera;
        let (sender, mut events) = futures::channel::mpsc::unbounded::<HostEvent>();
        let cad = meshmallow_cad::default_backend(move |event| {
            let _ = sender.unbounded_send(event);
        })
        .ok();
        cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                if this
                    .update(cx, |proof, cx| proof.receive(event, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        // Let the first frame show before the kernel occupies the page.
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(300))
                .await;
            let _ = this.update(cx, |proof, cx| proof.regenerate_parts(cx));
        })
        .detach();
        let software = window
            .gpu_specs()
            .is_some_and(|specs| specs.is_software_emulated);
        let gpu = graphics_backend().map(|backend| {
            SharedString::from(if software {
                format!("{backend} (software)")
            } else {
                backend.to_owned()
            })
        });
        Self {
            scene: Rc::new(scene),
            camera,
            revision: 0,
            preview: Rc::default(),
            cad,
            status: "Regenerating the bracket in WebAssembly…".into(),
            drag: None,
            webmcp: None,
            gpu,
        }
    }

    fn regenerate_parts(&mut self, cx: &mut Context<Self>) {
        let Some(cad) = &self.cad else {
            self.status = "The CAD kernel is unavailable".into();
            cx.notify();
            return;
        };
        for part in &self.scene.parts {
            cad.regenerate(part.id, part.clone());
        }
    }

    fn receive(&mut self, event: HostEvent, cx: &mut Context<Self>) {
        match event {
            HostEvent::Regenerated(result) => {
                let name = self
                    .scene
                    .part(result.part_id)
                    .map(|part| part.name.clone())
                    .unwrap_or_default();
                let stats = result.stats.clone();
                let issues = result.issues.len();
                let scene = Rc::make_mut(&mut self.scene);
                match scene.set_part_tessellation(
                    result.part_id,
                    result.stamp,
                    result.mesh,
                    result.issues,
                ) {
                    Ok(true) => {
                        self.revision += 1;
                        self.status = format!(
                            "{name} regenerated in WebAssembly in {:.0} ms · {} B-rep faces · {} triangles{}",
                            stats.total_ms,
                            stats.brep_faces,
                            stats.triangles,
                            if issues == 0 {
                                String::new()
                            } else {
                                format!(" · {issues} issues")
                            }
                        )
                        .into();
                    }
                    Ok(false) => {}
                    Err(error) => self.status = format!("{name}: {error:#}").into(),
                }
            }
            HostEvent::RegenFailed { issue, .. } => {
                self.status = format!("Regeneration failed: {}", issue.message).into();
            }
            HostEvent::WorkerRestarted { reason } => self.status = reason.into(),
            _ => return,
        }
        cx.notify();
    }

    fn header(&self) -> impl IntoElement {
        let backend = self
            .gpu
            .clone()
            .unwrap_or_else(|| "WebGPU or WebGL2".into());
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .h(px(44.))
            .px_4()
            .bg(rgb(SURFACE))
            .border_b_1()
            .border_color(rgb(HAIRLINE))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .size(px(22.))
                            .rounded_md()
                            .bg(rgb(ACCENT))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(rgb(ON_ACCENT))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("M"),
                    )
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(TEXT))
                            .child("Meshmallow"),
                    )
                    .child(pill("Web preview", true)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(pill("GPUI 0.3", false))
                    .child(pill("wasm32", false))
                    .child(pill(backend, false)),
            )
    }

    fn sidebar(&self) -> impl IntoElement {
        let objects = self.scene.objects.iter().map(|object| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .px_2()
                .py_1()
                .rounded_md()
                .when(object.is_part(), |row| row.bg(rgb(ACCENT_SOFT)))
                .child(
                    div()
                        .text_color(rgb(TEXT))
                        .text_sm()
                        .child(SharedString::from(object.name.clone())),
                )
                .child(
                    div()
                        .text_color(rgb(TEXT_FAINT))
                        .text_xs()
                        .child(SharedString::from(object.kind().to_owned())),
                )
        });
        let (webmcp, tool_names) = match &self.webmcp {
            Some(registration) => (
                format!("Registered on {}", registration.surface.label()),
                registration.tools.join(", "),
            ),
            None => (
                "Not available in this browser".to_owned(),
                tools::TOOLS
                    .iter()
                    .map(|tool| tool.name)
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
        };
        div()
            .flex()
            .flex_col()
            .w(px(260.))
            .p_3()
            .gap_1()
            .bg(rgb(SURFACE))
            .border_r_1()
            .border_color(rgb(HAIRLINE))
            .child(section("Scene"))
            .children(objects)
            .child(div().h(px(12.)))
            .child(section("WebMCP"))
            .child(
                div()
                    .px_2()
                    .text_sm()
                    .text_color(rgb(TEXT_MUTED))
                    .child(webmcp),
            )
            .child(
                div()
                    .px_2()
                    .text_xs()
                    .text_color(rgb(TEXT_FAINT))
                    .child(format!("Tools: {tool_names}")),
            )
    }

    fn viewport(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let scene = self.scene.clone();
        let camera = self.camera;
        let revision = self.revision;
        let cache = self.preview.clone();
        div()
            .id("viewport")
            .relative()
            .flex_1()
            .h_full()
            .overflow_hidden()
            .bg(rgb(CANVAS))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|proof, event: &MouseDownEvent, _, _| {
                    proof.drag = Some(event.position);
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|proof, _, _, _| proof.drag = None),
            )
            .on_mouse_move(cx.listener(|proof, event: &MouseMoveEvent, _, cx| {
                let Some(last) = proof.drag else {
                    return;
                };
                if event.pressed_button != Some(MouseButton::Left) {
                    proof.drag = None;
                    return;
                }
                let delta = event.position - last;
                proof
                    .camera
                    .orbit(Vec2::new(f32::from(delta.x), f32::from(delta.y)));
                proof.drag = Some(event.position);
                cx.notify();
            }))
            .on_scroll(cx.listener(|proof, event: &ScrollEvent, _, cx| {
                let delta = event.delta.pixel_delta(px(16.));
                proof.camera.zoom(f32::from(delta.y) * 0.25);
                cx.notify();
            }))
            .child(
                canvas(
                    move |bounds, _, _| {
                        let size =
                            Vec2::new(f32::from(bounds.size.width), f32::from(bounds.size.height));
                        cache.borrow_mut().facets(&scene, &camera, revision, size)
                    },
                    move |bounds, facets, window, _| paint(bounds, &facets, window),
                )
                .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .top(px(12.))
                    .left(px(12.))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(gpui::rgba(0x1b1c1fcc))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .text_xs()
                    .text_color(rgb(TEXT_MUTED))
                    .child("Studio · drag to orbit · scroll to zoom"),
            )
    }

    fn status_bar(&self) -> impl IntoElement {
        let facets = self.preview.borrow().len();
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .h(px(28.))
            .px_3()
            .bg(rgb(SURFACE))
            .border_t_1()
            .border_color(rgb(HAIRLINE))
            .text_xs()
            .text_color(rgb(TEXT_MUTED))
            .child(self.status.clone())
            .child(div().text_color(rgb(TEXT_FAINT)).child(format!(
                "{facets} preview facets · meshmallow-core in wasm32"
            )))
    }
}

impl Render for Proof {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(CANVAS))
            .font_family(crate::fonts::FAMILY)
            .text_color(rgb(TEXT))
            .child(self.header())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h_0()
                    .child(self.sidebar())
                    .child(self.viewport(cx)),
            )
            .child(self.status_bar())
    }
}

/// Which API GPUI's canvas ended up on. It tries WebGPU and falls back to
/// WebGL2; a canvas answers `getContext("webgpu")` only if it is WebGPU's.
fn graphics_backend() -> Option<&'static str> {
    use wasm_bindgen::JsCast as _;
    let canvas = web_sys::window()?
        .document()?
        .query_selector("body > canvas")
        .ok()??;
    let get_context = js_sys::Reflect::get(&canvas, &"getContext".into())
        .ok()?
        .dyn_into::<js_sys::Function>()
        .ok()?;
    let webgpu = get_context.call1(&canvas, &"webgpu".into()).ok()?;
    Some(if webgpu.is_null() || webgpu.is_undefined() {
        "WebGL2"
    } else {
        "WebGPU"
    })
}

fn pill(label: impl Into<SharedString>, accent: bool) -> impl IntoElement {
    div()
        .px_2()
        .py(px(2.))
        .rounded_md()
        .border_1()
        .text_xs()
        .when(accent, |pill| {
            pill.bg(rgb(ACCENT_SOFT))
                .border_color(rgb(ACCENT_BORDER))
                .text_color(rgb(ACCENT))
        })
        .when(!accent, |pill| {
            pill.bg(rgb(RAISED))
                .border_color(rgb(BORDER))
                .text_color(rgb(TEXT_MUTED))
        })
        .child(label.into())
}

fn section(title: &'static str) -> impl IntoElement {
    div()
        .px_2()
        .pb_1()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(TEXT_FAINT))
        .child(title)
}

/// Facets for one viewport size, camera and scene revision.
#[derive(Default)]
struct PreviewCache {
    key: Option<(u64, [u32; 2], [u32; 6])>,
    facets: Rc<Vec<Facet>>,
}

impl PreviewCache {
    fn facets(
        &mut self,
        scene: &Scene,
        camera: &Camera,
        revision: u64,
        size: Vec2,
    ) -> Rc<Vec<Facet>> {
        let key = (
            revision,
            size.to_array().map(f32::to_bits),
            [
                camera.yaw,
                camera.pitch,
                camera.distance,
                camera.target.x,
                camera.target.y,
                camera.target.z,
            ]
            .map(f32::to_bits),
        );
        if self.key != Some(key) {
            let mut facets = preview::facets(scene, camera, size);
            // Overlap neighbours so their antialiased edges leave no seams.
            for facet in &mut facets {
                facet.points = preview::dilate(&facet.points, 0.6);
            }
            self.facets = Rc::new(facets);
            self.key = Some(key);
        }
        self.facets.clone()
    }

    fn len(&self) -> usize {
        self.facets.len()
    }
}

fn paint(bounds: Bounds<Pixels>, facets: &[Facet], window: &mut Window) {
    let origin = bounds.origin;
    for facet in facets {
        let mut builder = PathBuilder::fill();
        for (index, corner) in facet.points.iter().enumerate() {
            let at = point(origin.x + px(corner.x), origin.y + px(corner.y));
            if index == 0 {
                builder.move_to(at);
            } else {
                builder.line_to(at);
            }
        }
        builder.close();
        if let Ok(path) = builder.build() {
            let [r, g, b] = facet.color;
            window.paint_path(path, Rgba { r, g, b, a: 1.0 });
        }
    }
}
