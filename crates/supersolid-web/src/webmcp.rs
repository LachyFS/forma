//! Registers [`crate::tools`] with the browser's WebMCP API so in-browser
//! agents can call them, and does nothing where the API is missing. The same
//! calls are also reachable as `window.supersolid.callTool(name, input)` for
//! pages and tests without WebMCP.
//!
//! The current draft (W3C Web Machine Learning CG, December 2026) puts the
//! API on `document.modelContext`:
//!
//! ```text
//! registerTool(tool, { signal }) -> Promise<undefined>
//! tool = { name, title, description, inputSchema, outputSchema,
//!          annotations: { readOnlyHint, untrustedContentHint, consequentialHint },
//!          execute(input, { signal }) -> Promise<any> }
//! ```
//!
//! Chrome's first dev trial (early 2026) put it on `navigator.modelContext`
//! with `registerTool(tool)` returning nothing and `unregisterTool(name)`;
//! that shape is used when it is the only one present. See
//! `docs/WEBMCP.md` for the API and its history.
use crate::tools::{TOOLS, Tool};
use futures::channel::oneshot;
use futures::future::{self, Either, LocalBoxFuture};
use js_sys::{Function, JSON, Object, Promise, Reflect};
use serde_json::{Value, json};
use std::rc::Rc;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};

/// Answers a tool call: the tool name and its JSON input, to a JSON result
/// or a message for the agent. Polled from a microtask, outside any other
/// Rust code, so it may borrow the app.
pub type Handler =
    Rc<dyn Fn(&'static str, Value) -> LocalBoxFuture<'static, Result<Value, String>>>;

/// Where the tools were registered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    /// `document.modelContext`, the current draft.
    Document,
    /// `navigator.modelContext`, Chrome's early-2026 dev trial.
    Navigator,
}

impl Surface {
    pub fn label(self) -> &'static str {
        match self {
            Self::Document => "document.modelContext",
            Self::Navigator => "navigator.modelContext",
        }
    }
}

/// Live registrations. Dropping this unregisters the tools.
pub struct Registration {
    pub surface: Surface,
    pub tools: Vec<&'static str>,
    context: JsValue,
    abort: Option<web_sys::AbortController>,
    _execute: Vec<Closure<dyn FnMut(JsValue, JsValue) -> Promise>>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        match (&self.abort, self.surface) {
            (Some(abort), _) => abort.abort(),
            (None, Surface::Navigator) => {
                if let Ok(unregister) = method(&self.context, "unregisterTool") {
                    for name in &self.tools {
                        let _ = unregister.call1(&self.context, &JsValue::from_str(name));
                    }
                }
            }
            (None, Surface::Document) => {}
        }
    }
}

/// The browser's model context, if it has one.
fn model_context() -> Option<(Surface, JsValue)> {
    let window = web_sys::window()?;
    let present = |value: JsValue| (!value.is_undefined() && !value.is_null()).then_some(value);
    if let Some(document) = window.document()
        && let Some(context) = Reflect::get(&document, &"modelContext".into())
            .ok()
            .and_then(present)
    {
        return Some((Surface::Document, context));
    }
    Reflect::get(&window.navigator(), &"modelContext".into())
        .ok()
        .and_then(present)
        .map(|context| (Surface::Navigator, context))
}

fn method(target: &JsValue, name: &str) -> Result<Function, JsValue> {
    Reflect::get(target, &name.into())?
        .dyn_into::<Function>()
        .map_err(|_| JsValue::from_str(&format!("modelContext.{name} is not a function")))
}

/// Register every tool. Returns `None` when the page has no WebMCP API.
pub fn register(handler: Handler) -> Result<Option<Registration>, JsValue> {
    let Some((surface, context)) = model_context() else {
        return Ok(None);
    };
    let register_tool = method(&context, "registerTool")?;
    let abort = match surface {
        Surface::Document => Some(web_sys::AbortController::new()?),
        Surface::Navigator => None,
    };
    let mut execute = Vec::new();
    let mut tools = Vec::new();
    for tool in TOOLS {
        let closure = execute_closure(tool, handler.clone());
        let descriptor = descriptor(tool, closure.as_ref())?;
        let result = match &abort {
            Some(abort) => {
                let options = Object::new();
                Reflect::set(&options, &"signal".into(), &abort.signal())?;
                register_tool.call2(&context, &descriptor, &options)
            }
            None => register_tool.call1(&context, &descriptor),
        };
        match result {
            Ok(value) => {
                // The current draft returns a promise that rejects on a bad
                // descriptor or a duplicate name.
                if let Ok(catch) = method(&value, "catch") {
                    let name = tool.name;
                    let report = Closure::once_into_js(move |error: JsValue| {
                        web_sys::console::warn_2(
                            &format!("WebMCP rejected the {name} tool:").into(),
                            &error,
                        );
                    });
                    let _ = catch.call1(&value, &report);
                }
                tools.push(tool.name);
            }
            Err(error) => {
                web_sys::console::warn_2(
                    &format!("WebMCP could not register the {} tool:", tool.name).into(),
                    &error,
                );
            }
        }
        execute.push(closure);
    }
    Ok(Some(Registration {
        surface,
        tools,
        context,
        abort,
        _execute: execute,
    }))
}

/// The JavaScript tool object `registerTool` takes.
fn descriptor(tool: &Tool, execute: &JsValue) -> Result<JsValue, JsValue> {
    let descriptor = JSON::parse(&tool.descriptor().to_string())?;
    Reflect::set(&descriptor, &"execute".into(), execute)?;
    Ok(descriptor)
}

/// `execute(input, { signal })`: JSON in, a promise of a plain JSON object
/// out. A tool that fails resolves to `{ ok: false, error }` rather than
/// rejecting, because Chrome replaces a rejection's message with a generic
/// "Tool execution failed" before the agent sees it. Aborting `signal`
/// rejects with its reason and drops the call (a call still waiting for the
/// Studio never runs).
fn execute_closure(
    tool: &Tool,
    handler: Handler,
) -> Closure<dyn FnMut(JsValue, JsValue) -> Promise> {
    let name = tool.name;
    Closure::new(move |input: JsValue, options: JsValue| -> Promise {
        let handler = handler.clone();
        let signal = abort_signal(&options);
        // Run in a microtask so the call never re-enters Rust that is
        // already running (an agent may call from inside another callback).
        wasm_bindgen_futures::future_to_promise(until_aborted(signal, async move {
            let output = match to_json(&input) {
                Ok(input) => handler(name, input).await,
                Err(message) => Err(message),
            };
            let output = output.unwrap_or_else(|error| json!({ "ok": false, "error": error }));
            JSON::parse(&output.to_string())
        }))
    })
}

/// `options.signal`, when the caller passed an `AbortSignal`.
fn abort_signal(options: &JsValue) -> Option<web_sys::AbortSignal> {
    if !options.is_object() {
        return None;
    }
    Reflect::get(options, &"signal".into())
        .ok()?
        .dyn_into::<web_sys::AbortSignal>()
        .ok()
}

/// Run `work`, or reject with the signal's reason as soon as it aborts.
async fn until_aborted(
    signal: Option<web_sys::AbortSignal>,
    work: impl Future<Output = Result<JsValue, JsValue>>,
) -> Result<JsValue, JsValue> {
    let Some(signal) = signal else {
        return work.await;
    };
    if signal.aborted() {
        return Err(abort_reason(&signal));
    }
    let (sender, receiver) = oneshot::channel::<()>();
    let mut sender = Some(sender);
    let listener = Closure::<dyn FnMut()>::new(move || {
        if let Some(sender) = sender.take() {
            let _ = sender.send(());
        }
    });
    let callback = listener.as_ref().unchecked_ref();
    let _ = signal.add_event_listener_with_callback("abort", callback);
    let result = match future::select(std::pin::pin!(work), receiver).await {
        Either::Left((result, _)) => result,
        Either::Right(_) => Err(abort_reason(&signal)),
    };
    let _ = signal.remove_event_listener_with_callback("abort", callback);
    result
}

fn abort_reason(signal: &web_sys::AbortSignal) -> JsValue {
    let reason = signal.reason();
    if !reason.is_undefined() {
        return reason;
    }
    web_sys::DomException::new_with_message_and_name("The tool call was cancelled", "AbortError")
        .map_or_else(|error| error, Into::into)
}

fn to_json(value: &JsValue) -> Result<Value, String> {
    if value.is_undefined() || value.is_null() {
        return Ok(Value::Null);
    }
    // Early Chrome builds passed the input as a JSON string.
    let text = match value.as_string() {
        Some(text) => text,
        None => JSON::stringify(value)
            .map_err(|_| "The tool input could not be read as JSON".to_owned())?
            .as_string()
            .unwrap_or_default(),
    };
    serde_json::from_str(&text)
        .map_err(|error| format!("The tool input is not valid JSON: {error}"))
}

fn js_error(message: &str) -> JsValue {
    js_sys::Error::new(message).into()
}

/// Tell the page (and test harnesses) what was registered, as a
/// `supersolid:webmcp` event on `window` and `window.supersolidWebMcp`.
pub fn announce(registration: Option<&Registration>) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let detail = match registration {
        Some(registration) => serde_json::json!({
            "surface": registration.surface.label(),
            "tools": registration.tools,
        }),
        None => serde_json::json!({ "surface": null, "tools": [] }),
    };
    let Ok(detail) = JSON::parse(&detail.to_string()) else {
        return;
    };
    let _ = Reflect::set(&window, &"supersolidWebMcp".into(), &detail);
    let init = web_sys::CustomEventInit::new();
    init.set_detail(&detail);
    if let Ok(event) = web_sys::CustomEvent::new_with_event_init_dict("supersolid:webmcp", &init) {
        let _ = window.dispatch_event(&event);
    }
}

/// `window.supersolid = { tools, callTool(name, input, { signal }) }`: the
/// same tools without WebMCP, for the page itself and for tests. `tools`
/// holds the descriptors WebMCP receives (without `execute`). Unlike
/// WebMCP's `execute`, `callTool` rejects with the tool's message when it
/// fails.
pub fn expose_direct_calls(handler: Handler) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let api = Object::new();
    let descriptors: Vec<Value> = TOOLS.iter().map(Tool::descriptor).collect();
    if let Ok(tools) = JSON::parse(&Value::Array(descriptors).to_string()) {
        let _ = Reflect::set(&api, &"tools".into(), &tools);
    }
    let call = Closure::<dyn FnMut(JsValue, JsValue, JsValue) -> Promise>::new(
        move |name: JsValue, input: JsValue, options: JsValue| -> Promise {
            let handler = handler.clone();
            let signal = abort_signal(&options);
            wasm_bindgen_futures::future_to_promise(until_aborted(signal, async move {
                let name = name.as_string().unwrap_or_default();
                let tool = crate::tools::tool(&name)
                    .ok_or_else(|| js_error(&format!("Unknown tool {name}")))?;
                let input = to_json(&input).map_err(|message| js_error(&message))?;
                let output = handler(tool.name, input)
                    .await
                    .map_err(|message| js_error(&message))?;
                JSON::parse(&output.to_string())
            }))
        },
    );
    let _ = Reflect::set(&api, &"callTool".into(), call.as_ref());
    call.forget();
    let _ = Reflect::set(&window, &"supersolid".into(), &api);
}

/// Announce one recorded agent call as a `supersolid:agent-call` event on
/// `window`, and keep the last 200 in `window.supersolidAgentLog`.
pub fn dispatch_agent_call(call: &Value) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let Ok(detail) = JSON::parse(&call.to_string()) else {
        return;
    };
    let log = Reflect::get(&window, &"supersolidAgentLog".into())
        .ok()
        .filter(js_sys::Array::is_array)
        .map(|log| log.unchecked_into::<js_sys::Array>())
        .unwrap_or_else(|| {
            let log = js_sys::Array::new();
            let _ = Reflect::set(&window, &"supersolidAgentLog".into(), &log);
            log
        });
    log.push(&detail);
    if log.length() > 200 {
        log.shift();
    }
    let init = web_sys::CustomEventInit::new();
    init.set_detail(&detail);
    if let Ok(event) =
        web_sys::CustomEvent::new_with_event_init_dict("supersolid:agent-call", &init)
    {
        let _ = window.dispatch_event(&event);
    }
}
