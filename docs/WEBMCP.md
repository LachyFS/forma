# WebMCP

WebMCP lets a web page offer tools to AI agents that run in the browser: a
browser's built-in assistant, an extension, or an agent driving the browser
through DevTools. Each tool is a name, a description, JSON Schemas for its
input and output, and a JavaScript function. The page runs the function with
the user's session and state, so an agent acts through the page's own logic
instead of scraping pixels. It is not MCP over the network; the name only
borrows the tool model.

Meshmallow in the browser (`crates/meshmallow-web`) registers its tools with
WebMCP where the browser has it and does nothing where it does not. This
document records the API as of 12 December 2026, how it got there, how to
test it, and the plan for Meshmallow's tool set.

## Status

| | |
| --- | --- |
| Specification | Draft Community Group Report of the W3C Web Machine Learning Community Group: [webmachinelearning.github.io/webmcp](https://webmachinelearning.github.io/webmcp/), source in [webmachinelearning/webmcp](https://github.com/webmachinelearning/webmcp) (`index.bs`) |
| Chrome | Dev trial since M146 behind a flag. Origin trial "WebMCP" from M149, extended to M162; an extension to M166 was requested on 11 December 2026 and is not confirmed. Stable is 160. ChromeStatus says Chrome plans to ship WebMCP based on the new (version 2) API before M166. |
| Edge | Its own origin trial from Edge 150. |
| Firefox, Safari | No implementation found. |
| Verified here | Chrome 158.0.8127.108 (stable), headless, with `--enable-features=WebMCP`: `document.modelContext` exists, Meshmallow's tools register with an `AbortSignal`, and `getTools()`, `executeTool()` and the DevTools `WebMCP` domain all reach them. |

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
`:tool-form-active` and `:tool-submit-active` pseudo-classes. Meshmallow draws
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

## Meshmallow's implementation

| File | Role |
| --- | --- |
| `crates/meshmallow-web/src/tools.rs` | The tool table and dispatcher: JSON in, JSON out, no browser code, tested natively. |
| `crates/meshmallow-web/src/webmcp.rs` | The bridge: finds the API, registers each tool with a wasm-bindgen closure as `execute`, and announces the result. |
| `web/webmcp-shim.js` | A dependency-free `document.modelContext` for browsers without one, following the draft above. Installs nothing where the API is native. |
| `web/webmcp-harness.js` | Calls every tool the way an agent would and logs the results, through the native API or the shim. |
| `scripts/verify-web.mjs` | Runs the harness in Chrome, and with `--native-webmcp` also calls a tool through the DevTools `WebMCP` domain. |

The bridge, step by step:

1. After the window opens, `webmcp::register` looks for
   `document.modelContext`, then the early-2026 `navigator.modelContext`. If
   neither exists it returns `None` and nothing else happens.
2. For each tool in `tools::TOOLS` it builds the descriptor (`name`, `title`,
   `description`, `inputSchema`, `outputSchema`, `annotations.readOnlyHint`)
   from JSON and adds an `execute` closure, then calls
   `registerTool(descriptor, { signal })`. A rejection is logged as a
   warning. On the legacy surface it calls `registerTool(descriptor)` and
   later `unregisterTool(name)`.
3. `execute` returns a promise and does its work in a microtask, so an agent
   calling from inside another callback never re-enters Rust that is already
   running. It reads the input as JSON (an object, or a JSON string as early
   Chrome builds passed), calls the app's handler, and resolves to a plain
   object or rejects with an `Error` whose message is meant for the agent.
4. The handler reaches the GPUI view through a `WeakEntity` and `AsyncApp`,
   so tools see live state: `get_scene_info` reports the bracket as up to
   date only once the in-browser CAD host has delivered it.
5. The `Registration` lives in the view. Dropping it aborts the signal and
   the browser removes the tools.
6. `window.meshmallowWebMcp` and a `meshmallow:webmcp` event on `window`
   tell the page what was registered and where.

Current tools:

| Tool | Input | Output |
| --- | --- | --- |
| `ping` | `{ message?: string }` (at most 1000 characters) | `{ ok, reply: "pong", echo, app, version }` |
| `get_scene_info` | `{ include_objects?: boolean }` (default true) | `counts` (objects, meshes, materials, parts, collections, vertices, faces), `parts` (id, name, feature count, `up_to_date`, issues), `bounds` of visible meshes, and `objects` (id, name, kind, visibility, parent, translation) |

Both are read-only (`readOnlyHint: true`).

Trying it:

```sh
scripts/build-web.sh
scripts/serve-web.sh            # then open http://127.0.0.1:8080/?webmcp=harness
node scripts/verify-web.mjs --harness          # shim, any Chrome
node scripts/verify-web.mjs --native-webmcp    # Chrome's own WebMCP
```

## Plan

1. **Mirror the command-line ops.** When the shared op vocabulary lands in
   `meshmallow-core/src/ops.rs`, every exec op becomes one tool: the op name
   as the tool name, its documentation as the description, its argument
   schema as `inputSchema`, and its result schema as `outputSchema`.
   `tools::call` dispatches to the op instead of a hand-written handler, so
   the command line and agents share one behaviour and one test suite.
2. **Edit through the Studio.** Mutating tools run through the same path as
   the UI (an undo checkpoint, the dirty flag, CAD invalidation), so an
   agent's edit can be undone like a user's. The handler holds the Studio
   entity instead of the proof view.
3. **Annotate honestly.** `readOnlyHint` on queries; `consequentialHint` on
   anything that leaves the document (export, download, overwrite);
   `untrustedContentHint` on results that carry imported names or file
   content.
4. **Long operations.** Tools that wait for CAD or a render resolve when the
   result is installed and honour `options.signal` to cancel. If tools are
   registered after an asynchronous load, wrap it in `waitForToolsUntil`.
5. **Version 2.** When Chrome ships the `toolManager` API, add it as a third
   surface in `webmcp.rs`, preferred when present, and keep
   `document.modelContext` until browsers drop it. The tool table does not
   change.
6. **Shipping.** Serve over HTTPS and add the origin trial token to
   `index.html` at deploy time while the API is in trial.
