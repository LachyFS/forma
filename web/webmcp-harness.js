// Calls Supersolid's WebMCP tools the way an in-browser agent would, through
// `document.modelContext` (native, or web/webmcp-shim.js), and logs each
// result. Open the app with `?webmcp=harness` to run it. It edits the open
// scene (a sphere is added, then undone). The outcome is in
// `window.supersolidHarness` and `<html data-webmcp-harness>` for scripts.

const results = [];
let resolveDone;
const done = new Promise((resolve) => { resolveDone = resolve; });
globalThis.supersolidHarness = { results, done };

function log(step, ok, value) {
  results.push({ step, ok, value });
  const line = `WebMCP harness: ${ok ? "PASS" : "FAIL"} ${step}`;
  (ok ? console.log : console.warn)(line, value);
  render();
}

function parse(output) {
  // The draft's executeTool resolves to the result serialized as JSON.
  return typeof output === "string" ? JSON.parse(output) : output;
}

async function call(tools, name, input = {}) {
  const tool = tools.find((candidate) => candidate.name === name);
  if (!tool) throw new Error(`${name} is not registered`);
  return parse(await document.modelContext.executeTool(tool, input));
}

// The error of a call that must fail. A failed tool resolves to
// `{ ok: false, error }`, because Chrome hides the message of a rejection;
// the surface itself may still reject.
async function rejects(tools, name, input) {
  try {
    const result = await call(tools, name, input);
    return result?.ok === false ? result.error : null;
  } catch (error) {
    return String(error.message || error);
  }
}

function registered() {
  if (globalThis.supersolidWebMcp) return Promise.resolve(globalThis.supersolidWebMcp);
  return new Promise((resolve) => {
    addEventListener("supersolid:webmcp", (event) => resolve(event.detail), { once: true });
  });
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function run() {
  const announced = await registered();
  log("tools registered", announced.tools.length >= 24, announced);
  const tools = await document.modelContext.getTools();
  log("getTools", tools.length >= 24, tools.map(({ name, annotations }) => ({ name, readOnly: annotations?.readOnlyHint })));

  const pong = await call(tools, "ping", { message: "hello from the harness" });
  log("ping", pong.reply === "pong" && pong.echo === "hello from the harness", pong);
  const bad = await rejects(tools, "ping", { message: 42 });
  log("ping rejects bad input", !!bad, bad);

  // The bracket regenerates in WebAssembly shortly after startup.
  let info;
  for (let attempt = 0; attempt < 240; attempt += 1) {
    info = await call(tools, "get_scene_info", { include_objects: false });
    if (info.stats.pending_parts === 0 && !info.viewport.cad_busy) break;
    await sleep(250);
  }
  log("get_scene_info", info.stats.objects > 0 && info.stats.pending_parts === 0, info.stats);

  const added = await call(tools, "add", { kind: "sphere", name: "Harness Ball", at: [1.35, 0.4, 1.45], size: 0.8, preset: "gold" });
  log("add", added.outcome.name === "Harness Ball" && added.selection.active?.name === "Harness Ball", added.outcome);
  await call(tools, "material", { target: "Harness Ball", preset: "copper" });
  const object = await call(tools, "get_object", { target: "Harness Ball" });
  log("material + get_object", object.materials[0].material.base_metalness > 0.5, object.info);
  const materials = await call(tools, "list_materials");
  log("list_materials", materials.presets.some((preset) => preset.name === "glass"), materials.presets.map((preset) => preset.name));

  const failed = await rejects(tools, "run_batch", { ops: [
    { op: "add", kind: "cube", name: "Never" },
    { op: "set", target: "Missing object", values: { visible: false } },
  ] });
  const unchanged = await call(tools, "get_scene_info", { include_objects: false });
  log("run_batch is a transaction", !!failed && unchanged.stats.objects === info.stats.objects + 1, failed);

  const selected = await call(tools, "select", { targets: ["Torus"] });
  log("select", selected.active?.name === "Torus", selected);
  const selection = await call(tools, "get_selection");
  log("get_selection", selection.objects.length === 1 && selection.mode === "object", selection);

  const image = await call(tools, "render_viewport_png", { max_size: 256, timeout_ms: 20000 });
  log("render_viewport_png", image.image.startsWith("data:image/png;base64,") && image.width <= 256, { ...image, image: `${image.image.length} chars` });

  // Leave the scene as it was: undo the material edit and the sphere.
  const first = await call(tools, "undo");
  const second = await call(tools, "undo");
  const back = await call(tools, "get_scene_info", { include_objects: false });
  log("undo", first.changed && second.changed && back.stats.objects === info.stats.objects, back.stats);
}

let panel;
function render() {
  if (!document.body) return;
  if (!panel) {
    panel = document.createElement("div");
    panel.id = "webmcp-harness";
    panel.style.cssText =
      "position:fixed;left:12px;bottom:40px;z-index:20;width:280px;padding:8px 10px;" +
      "border:1px solid #303237;border-radius:6px;background:#1b1c1fee;color:#abadb4;" +
      "font:12px/1.5 ui-monospace,Menlo,monospace;pointer-events:none";
    document.body.append(panel);
  }
  const source = globalThis.supersolidWebMcpShim ? "test shim" : "native";
  panel.innerHTML =
    `<div style="color:#e8e9ec;font-weight:600">WebMCP harness (${source})</div>` +
    results.map(({ step, ok }) =>
      `<div><span style="color:${ok ? "#6ccfb2" : "#f08a7e"}">${ok ? "PASS" : "FAIL"}</span> ${step}</div>`
    ).join("");
}

run()
  .catch((error) => log("harness", false, String(error && error.stack ? error.stack : error)))
  .finally(() => {
    const passed = results.length > 0 && results.every((result) => result.ok);
    document.documentElement.dataset.webmcpHarness = passed ? "passed" : "failed";
    console.log(`WebMCP harness: ${passed ? "all passed" : "FAILED"}`);
    resolveDone(passed);
  });
