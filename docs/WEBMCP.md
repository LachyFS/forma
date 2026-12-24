# WebMCP

WebMCP lets a web page offer tools to AI agents that run in the browser: a
browser's built-in assistant, an extension, or an agent driving the browser
through DevTools. Each tool is a name, a description, JSON Schemas for its
input and output, and a JavaScript function. The page runs the function with
the user's session and state, so an agent acts through the page's own logic
instead of scraping pixels. It is not MCP over the network; the name only
borrows the tool model.

Supersolid in the browser (`crates/supersolid-web`) registers its tools with
WebMCP where the browser has it and does nothing where it does not. This
document records the API as of 12 December 2026, how it got there, how to
test it, and how Supersolid implements it.

## Status

| | |
| --- | --- |
| Specification | Draft Community Group Report of the W3C Web Machine Learning Community Group: [webmachinelearning.github.io/webmcp](https://webmachinelearning.github.io/webmcp/), source in [webmachinelearning/webmcp](https://github.com/webmachinelearning/webmcp) (`index.bs`) |
| Chrome | Dev trial since M146 behind a flag. Origin trial "WebMCP" from M149, extended to M162; an extension to M166 was requested on 11 December 2026 and is not confirmed. Stable is 160. ChromeStatus says Chrome plans to ship WebMCP based on the new (version 2) API before M166. |
| Edge | Its own origin trial from Edge 150. |
| Firefox, Safari | No implementation found. |
| Verified here | Chrome 158.0.8127.108 (stable), headless, with `--enable-features=WebMCP`: `document.modelContext` exists, Supersolid's tools register with an `AbortSignal`, and `getTools()`, `executeTool()` and the DevTools `WebMCP` domain (`toolsAdded`, `invokeTool`, `toolResponded`) all reach them. |

Sources: the spec and its repository (`index.bs`, `README.md`,
`implementation-status.md`, `generalized-tool-calling.md`), Chromium's
[`script_tools`](https://chromium.googlesource.com/chromium/src/+/main/third_party/blink/renderer/core/script_tools/)
IDL, [developer.chrome.com/docs/ai/webmcp](https://developer.chrome.com/docs/ai/webmcp),
the [origin trial post](https://developer.chrome.com/blog/ai-webmcp-origin-trial),
[ChromeStatus feature 5117755740913664](https://chromestatus.com/feature/5117755740913664),
the DevTools protocol's
[`WebMCP.pdl`](https://raw.githubusercontent.com/ChromeDevTools/devtools-protocol/master/pdl/domains/WebMCP.pdl),
and Puppeteer's `docs/guides/webmcp.md`.

## The API

The entry point is `document.modelContext`, available in secure contexts
(HTTPS, or `http://localhost`).

```webidl
partial interface Document {
  [SecureContext, SameObject] readonly attribute ModelContext modelContext;
};

[Exposed=Window, SecureContext]
interface ModelContext : EventTarget {
  Promise<undefined> registerTool(ModelContextTool tool,
                                  optional ModelContextRegisterToolOptions options = {});
  undefined waitForToolsUntil(Promise<any> promise);
  Promise<sequence<Tool>> getTools(optional ModelContextGetToolOptions options = {});
  Promise<DOMString> executeTool(Tool tool, optional object inputObject,
                                 optional ModelContextExecuteToolOptions options = {});
  attribute EventHandler ontoolchange;
  attribute EventHandler ontoolactivated;
  attribute EventHandler ontoolcancel;
};

dictionary ModelContextRegisterToolOptions {
  sequence<USVString> exposedTo = [];
  AbortSignal signal;
};
dictionary ModelContextGetToolOptions { sequence<USVString> fromOrigins; };
dictionary ModelContextExecuteToolOptions { AbortSignal signal; };

dictionary ModelContextTool {
  required DOMString name;
  USVString title;
  required DOMString description;
  object inputSchema;     // a JSON Schema object, not a string
  object outputSchema;
  required ToolExecuteCallback execute;
  ToolAnnotations annotations;
};

dictionary ToolAnnotations {
  boolean readOnlyHint = false;
  boolean untrustedContentHint = false;
  boolean consequentialHint = false;
  boolean debugging = false;
};

dictionary ToolExecuteCallbackOptions { required AbortSignal signal; };
callback ToolExecuteCallback = Promise<any> (object inputObject,
                                             ToolExecuteCallbackOptions options);

[Exposed=Window, SecureContext]
interface Tool {
  readonly attribute DOMString name;
  readonly attribute DOMString title;
  readonly attribute DOMString description;
  readonly attribute object? inputSchema;
  readonly attribute object? outputSchema;
  readonly attribute WindowProxy? source;
  readonly attribute USVString origin;
  readonly attribute object? annotations;
};
```

Registering:

- `registerTool` resolves to `undefined`. It rejects with `InvalidStateError`
  for a duplicate name, an empty description, or a name that is not 1 to 128
  characters of `[A-Za-z0-9_.-]`, and with `NotAllowedError` when the
  permissions policy denies it.
- There is no `unregisterTool()`. Pass `options.signal` and abort its
  controller to remove a tool.
- `waitForToolsUntil(promise)` tells agents that more tools are coming until
  the promise settles, for pages that register asynchronously.

Executing:

- The browser calls `execute(input, { signal })`. `input` is a plain object
  matching `inputSchema`; `signal` aborts when the agent cancels.
- The spec serializes the resolved value with `JSON.stringify`; a value that
  does not serialize (such as `undefined`) rejects with `OperationError`.
  Chromium stringifies objects, converts primitives with `ToString`, passes a
  returned string through as is, and reports an empty result as "Operation
  succeeded". Returning a plain object, or a string, works everywhere. The
  `{ content: [{ type: "text", text }] }` shape seen in some samples is an
  MCP-B convention, not part of WebMCP.
- A rejected promise is the error the agent sees. Chrome also logs it to the
  console as `WebMCP tool execution failed: ...`.

Discovering and calling from the page or another frame:

- `getTools()` lists tools; `executeTool(tool, input)` runs one and resolves
  to its JSON. Chromium declares the result `DOMString?`, `null` when the
  tool started a navigation. `executeTool` works only within the same
  top-level traversable, otherwise `InvalidStateError`.
- Cross-origin visibility needs both sides: `exposedTo` on the registering
  frame and `fromOrigins` on the caller.

Events: `toolchange` (a plain `Event`), `toolactivated` (`ToolActivatedEvent`
with `toolName`) and `toolcancel` (`ToolCancelEvent` with `toolName`).

Permissions: the policy-controlled feature is `"tools"`, default allowlist
`'self'`. Same-origin iframes work by default; cross-origin iframes need
`allow="tools"`; `Permissions-Policy: tools=()` turns it off.

Chromium additions and milestones: `resumeTool(token, callback)` behind the
`WebMCPContinuations` flag. Chrome's documentation lists the `debugging`
annotation from 156, `outputSchema` from 159 and `waitForToolsUntil` from 160.

## How the API changed in 2026

Samples from early 2026 use a different shape. The original February draft
had `navigator.modelContext` with `provideContext()`, `clearContext()`,
`registerTool()`, `unregisterTool()` and `execute(input, client)`.

| Date (2026) | Change |
| --- | --- |
| 5 March | `provideContext()` and `clearContext()` removed (#132) |
| 26 to 27 March | `AbortSignal` replaces `unregisterTool()` (#147, #156) |
| 27 May | The getter moves from `Navigator` to `Document` (#184) |
| 8 June | `registerTool` returns a promise (#200) |
| 11 June | `ModelContextClient` and `requestUserInteraction()` removed (#205) |
| 8 July | `navigator.modelContextTesting` removed from Chromium and WPT |
| 21 July | `getTools()` (#223) |
| 14 to 17 August | `executeTool()`, then its input changes from a JSON string to an object (#226, #246) |
| 17 September | Events (#245) |
| 8 October | The declarative API leaves the spec (#338) |
| 2 November | `outputSchema` (#254) |
| 19 November | The `Tool` interface (#348) |
| 24 November | `waitForToolsUntil()` (#373) |

### Version 2 is coming

The `generalized-tool-calling.md` explainer, merged on 2 December 2026,
proposes a broader API: `window.toolManager.registerTool()`,
`window.getTools()` with a `ToolObserver`, `tool.execute()`, and the
description, schemas and annotations grouped under
`naturalLanguageProperties`. Chromium has it behind the `WebMCPv2` flag, and
ChromeStatus says Chrome will ship WebMCP on this API before M166. It is an
explainer, not spec text, and details are still moving.

### The declarative API

Chrome also implements a declarative form API (`DeclarativeWebMCP`), though
the spec dropped it: `toolname`, `tooldescription` and `toolautosubmit` on a
`<form>`, `toolparamdescription` on its fields, `SubmitEvent.agentInvoked`
and `respondWith(promise)` (after `preventDefault()`), and the CSS
`:tool-form-active` and `:tool-submit-active` pseudo-classes. Supersolid draws
its UI into a canvas and has no forms, so it does not use it.

## Testing

Turning it on in Chrome:

- `chrome://flags/#enable-webmcp-testing`, or start Chrome with
  `--enable-features=WebMCP` (this also enables `DeclarativeWebMCP`).
  `--enable-experimental-web-platform-features` works too. This works in
  headless Chrome (checked with 158).
- For a deployment, an origin trial token for "WebMCP"
  (`<meta http-equiv="origin-trial" content="...">`).

Calling tools:

- From the page: `const tools = await document.modelContext.getTools()`,
  then `await document.modelContext.executeTool(tools[0], { ... })`.
- DevTools protocol, experimental `WebMCP` domain: `WebMCP.enable` (fires
  `toolsAdded` for every registered tool), `WebMCP.invokeTool({ frameId,
  toolId, input })` returning an `invocationId`, `WebMCP.cancelInvocation`,
  and the events `toolsAdded`, `toolsRemoved`, `toolInvoked` and
  `toolResponded { status, output, errorText }`. `toolName` is a deprecated
  alternative to `toolId`.
- Puppeteer (Chrome 151 and later): `page.webmcp.tools()` and
  `tool.execute(input)`.
- `chrome-devtools-mcp --categoryExperimentalWebmcp` adds
  `list_webmcp_tools` and `execute_webmcp_tool`, so a desktop agent can call
  the page's tools.
- DevTools has a WebMCP pane under Application, and the "Model Context Tool
  Inspector" extension lists and calls tools (it needs a Gemini API key).

Polyfills, for browsers without the API:

- [`@w3c/webmcp-polyfill`](https://www.npmjs.com/package/@w3c/webmcp-polyfill)
  (0.2.2, 10 December 2026) is the official one. It installs
  `document.modelContext` only when no native one exists. It has no
  declarative forms, `waitForToolsUntil` does nothing, results are always
  JSON, its events are untrusted, and frame discovery waits 500 ms.
- [`@mcp-b/global`](https://www.npmjs.com/package/@mcp-b/global) (7.0.0)
  wraps the native or W3C implementation and adds MCP transports, prompts,
  resources and the `{ content, isError }` result convention.
- `webmcp-types` has TypeScript declarations.

## Supersolid's implementation

| File | Role |
| --- | --- |
| `crates/supersolid-web/src/tools.rs` | The tool table and dispatcher: names, descriptions, JSON Schemas, annotations, and `call(host, name, input)`. No browser code; tested natively against a plain scene. |
| `crates/supersolid-web/src/host.rs` | Implements the table's `ToolHost` over the live Studio (`supersolid::StudioHandle`), answers `render_viewport_png`, and records each call in the Studio's agent log. |
| `crates/supersolid-web/src/webmcp.rs` | The bridge: finds the API, registers each tool with a wasm-bindgen closure as `execute`, exposes `window.supersolid.callTool`, and forwards agent-log entries to the page. |
| `web/webmcp-shim.js` | A dependency-free `document.modelContext` for browsers without one, following the draft above. Loaded only with `?webmcp=shim` or `?webmcp=harness`, and installs nothing where the API is native. |
| `web/webmcp-harness.js` | Calls the tools the way an agent would and shows the results (`?webmcp=harness`). |
| `scripts/verify-web.mjs` | Runs an agent session in Chrome through `document.modelContext` (the shim, or Chrome's own with `--native-webmcp`, which also lists and calls tools through the DevTools `WebMCP` domain). |

The bridge, step by step:

1. As soon as the module starts, before GPUI and the Studio
   (`host::register`, called first in `start()`), `webmcp::register` looks
   for `document.modelContext`, then the early-2026
   `navigator.modelContext`. If neither exists it registers nothing (the
   direct calls below still work). Calls that arrive before the Studio is up
   wait for it: `host::ready` hands the Studio over once its window is open
   and the autosave has been restored, so an agent never edits a scene the
   restore then replaces. If the page gives up on starting (no graphics, a
   trap), `index.html` calls the module's `stopped()` and waiting calls fail
   with "Supersolid stopped before it was ready".
2. For each tool it builds the descriptor (`name`, `title`, `description`,
   `inputSchema`, `outputSchema`, and `annotations` with `readOnlyHint`,
   `consequentialHint` and `untrustedContentHint`) and adds an `execute`
   closure, then calls `registerTool(descriptor, { signal })` with one
   shared `AbortController`. A rejection is logged as a warning. The tools
   stay registered for the page's lifetime.
3. `execute` returns a promise and runs the call in a microtask, so an agent
   calling from inside another callback never re-enters Rust that is
   already running. It reads the input (an object, or a JSON string as
   early Chrome builds passed), runs the tool against the Studio, and
   resolves to a plain object. A tool that fails resolves to
   `{ "ok": false, "error": "<message for the agent>" }` instead of
   rejecting, because Chrome replaces a rejection's message with a generic
   one before the agent sees it (table below). Aborting the `signal` in
   `execute`'s options rejects at once with the signal's reason (an
   `AbortError`) and drops the call: a call still waiting for the Studio
   never runs, and `render_viewport_png` stops waiting for samples.
4. Edits run through the Studio's own path: `supersolid_core::ops` applies
   them as one transaction, the Studio records one undo step, marks the
   document dirty, invalidates CAD and redraws. A failing op leaves the
   scene untouched.
5. `render_viewport_png` waits, polling every 50 ms, until the viewport has
   drawn the current scene (in Rendered mode, the requested samples) and
   CAD is idle, or until `timeout_ms`, then returns the viewport scaled to
   `max_size` as a PNG data URL.
6. Every call is recorded with `StudioHandle::record_agent_call` (tool, a
   one-line summary of the input and of the result or error, and whether it
   changed the scene). Rust code can `subscribe_agent_calls` for a channel
   of them. The page gets each one as a `supersolid:agent-call` event on
   `window`, and the last 200 in `window.supersolidAgentLog`. The Studio has
   no UI for this feed yet.
7. `window.supersolidWebMcp` and a `supersolid:webmcp` event tell the page
   what was registered and on which surface. `window.supersolid` offers
   `tools` (the descriptors) and `callTool(name, input, { signal })`, which
   runs the same code without WebMCP, for scripts and tests. It rejects
   with the tool's message when the tool fails.

Why failures resolve: Chrome 158 does not pass a rejection's message on.

| Caller | What a rejected `execute` gives it |
| --- | --- |
| The shim | The `Error` itself |
| Chrome's `document.modelContext.executeTool` (158) | Only `OperationError: Tool execution failed.`; Chrome logs the message to the console as `WebMCP tool execution failed: ...` |
| DevTools `WebMCP.invokeTool` (158) | `toolResponded` with `status: "Error"`, an empty `errorText`, and the tool's `Error` in `exception.description` |

So every caller gets `{ "ok": false, "error": "op 1 (set): No object
named ..." }` as the result instead, the shape the MCP spec recommends for
tool errors (a result the model reads, not a protocol error). Successful
results of tools that change the scene carry `"ok": true`.

The tools:

| Tool | Annotations | Does |
| --- | --- | --- |
| `add` | untrusted | Add a primitive, CAD part, light, camera or empty (`AddOp` of `supersolid_core::ops`). |
| `set` | untrusted | Write dotted fields on an object or `@scene` (`SetOp`). |
| `remove` | untrusted | Delete an object (`RemoveOp`). |
| `duplicate` | untrusted | Copy an object (`DuplicateOp`). |
| `rename` | untrusted | Rename an object (`RenameOp`). |
| `parent` | untrusted | Parent or unparent an object (`ParentOp`). |
| `material` | untrusted | Apply a preset and fields to an object's material in slot 0, or in `slot` (`MaterialOp`). |
| `view` | untrusted | Move the view camera (`ViewOp`). |
| `insert_keyframe` | untrusted | Key an object's current values, or `values` set first, at a frame (`InsertKeyframeOp`). |
| `delete_keyframe` | untrusted | Delete an object's keys at a frame, or all of them (`DeleteKeyframeOp`). |
| `set_frame` | untrusted | Move the playhead and evaluate the animation there (`SetFrameOp`). |
| `set_frame_range` | untrusted | Set the playback range and the frame rate (`SetFrameRangeOp`). |
| `set_interpolation` | untrusted | Change how existing keys interpolate (`SetInterpolationOp`). |
| `add_geometry_nodes` | untrusted | Add a Geometry Nodes modifier with a starter graph, `passthrough` or `scatter_on_surface` (`AddGeometryNodesOp`). |
| `add_node` | untrusted | Add a node to the graph, with input `values` and `settings` (`AddNodeOp`). |
| `remove_node` | untrusted | Remove a node and its links (`RemoveNodeOp`). |
| `link_nodes` | untrusted | Link an output to an input; omitted sockets pick the first fit (`LinkNodesOp`). |
| `unlink_nodes` | untrusted | Remove the links into an input (`UnlinkNodesOp`). |
| `set_node` | untrusted | Change a node's inputs and settings, rename or move it (`SetNodeOp`). |
| `expose_input` | untrusted | Make a node input a field on the modifier (`ExposeInputOp`). |
| `set_modifier_input` | untrusted | Set exposed inputs by name (`SetModifierInputOp`). |
| `add_material_slot` | untrusted | Add a slot with an existing material, or a new one from a preset (`AddMaterialSlotOp`). |
| `remove_material_slot` | untrusted | Remove a slot; its faces fall back to the slot above (`RemoveMaterialSlotOp`). |
| `move_material_slot` | untrusted | Reorder slots; faces keep their materials (`MoveMaterialSlotOp`). |
| `set_slot_material` | untrusted | Put a material in one object's slot (`SetSlotMaterialOp`). |
| `assign_material_slot` | untrusted | Move `faces`, `all` faces, or with neither the faces selected in Edit mode, to a slot (`AssignMaterialSlotOp`). |
| `select_material_slot` | untrusted | Enter face Edit mode with exactly the slot's faces selected and list them (not an undo step). |
| `get_node_graph` | read-only, untrusted | A Geometry Nodes modifier's exposed inputs, nodes, links, and the evaluated result or the error naming the failing node (`ops::node_graph`). |
| `list_node_kinds` | read-only | Every geometry node type with its settings, sockets and defaults (`ops::node_kinds`). |
| `get_scene_info` | read-only, untrusted | The scene as `solid info --json` describes it, plus project, selection and viewport state. |
| `get_object` | read-only, untrusted | One object in full. |
| `list_materials` | read-only, untrusted | Scene materials and the preset names. |
| `get_selection` | read-only, untrusted | Selected objects and the edit mode. |
| `render_viewport_png` | read-only | The viewport as a PNG data URL, after it settles. |
| `select` | untrusted | Select objects (not an undo step). |
| `set_mode` | untrusted | Object mode, or face, edge or vertex edit mode. |
| `undo`, `redo` | | Step the Studio's history. |
| `frame_all` | untrusted | Fit the view to every visible object. |
| `set_view` | untrusted | Fixed view, projection and shading mode (not an undo step). |
| `run_batch` | untrusted | Several ops as one transaction and one undo step, with `dry_run`. |
| `new_scene` | consequential, untrusted | Replace the scene with the studio or an empty scene (undoable). |
| `load_scene_json` | consequential, untrusted | Replace the scene with a `.supersolid` document (validated, undoable). `notes` lists what had to be removed from a damaged one. |
| `save_scene_json` | read-only, untrusted | The scene as a `.supersolid` document. |
| `import_gltf` | untrusted | Add a glTF 2.0 file, given as base64 `data` (`.glb`, or `.gltf` with data URIs) or as a `.gltf` document in `gltf`; selects and frames the new objects, lists skipped features in `notes` (one undo step). |
| `export_gltf` | read-only, untrusted | The visible scene, or the objects in `ids`, as a base64 `.glb` (default) or `.gltf`, with the exporter's `notes`. |
| `ping` | read-only | Check the page answers. |

The op tools (the eight scene ops above, the five keyframe ops, the eight
geometry node ops and the six material slot ops) take the op's JSON without
its `op` tag, exactly as `solid exec` does, and their input schemas are generated from the op
types with `schemars`, with every `$ref` inlined so agents that do not
resolve references still see every field. All inputs reject unknown
fields. The geometry node tools are the same ops as `solid nodes`: every
edit re-evaluates the object and its outcome notes carry the result
(`Result: 6724 vertices, 12801 faces`) or the error naming the failing
node. When the Studio's node tab is open on that modifier, the graph
updates as the agent edits it, and each edit is one undo step. The material
slot tools are the same ops as `solid slot` (see
[Material slots](MATERIALS.md#material-slots)); the Studio adds two hooks
for them: `assign_material_slot` without `faces` or `all` assigns the faces
selected in Edit mode, and `select_material_slot` selects the slot's faces
instead of only listing them. The
`supersolid-web` skill (`skills/supersolid-web/SKILL.md`) explains how an
agent connects, with examples and pitfalls.

Trying it:

```sh
scripts/build-web.sh
scripts/serve-web.sh            # then open http://127.0.0.1:8080/?webmcp=harness
node scripts/verify-web.mjs                    # shim, any Chrome
node scripts/verify-web.mjs --native-webmcp    # Chrome's own WebMCP and the DevTools domain
```

## Not done yet

- **Before the module runs.** The tools appear once the WebAssembly module
  has been downloaded and instantiated, not with the HTML. `index.html`
  calls `waitForToolsUntil` with a promise that settles at registration
  (or when the page gives up), but Chrome 158 does not have that method
  (it arrives in 160), so there agents that list tools during the module
  download see none yet.
- **Files on disk.** `import_gltf` and `export_gltf` carry a glTF file in the
  call, and `load_scene_json` and `save_scene_json` a scene. No tool reads or
  writes a file on disk, and none takes OBJ, STL or STEP; those stay with the
  user (the Studio's File commands) and the `solid` CLI.
- **An agent panel.** The agent-call feed exists in Rust and in the page,
  but the Studio does not show it.
- **Version 2.** When Chrome ships the `toolManager` API, add it as a third
  surface in `webmcp.rs`, preferred when present, and keep
  `document.modelContext` until browsers drop it. The tool table does not
  change.
- **Shipping.** Serve over HTTPS and add the origin trial token to
  `index.html` at deploy time while the API is in trial.
