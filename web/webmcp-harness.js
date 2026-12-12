// Calls Meshmallow's WebMCP tools the way an in-browser agent would, through
// `document.modelContext` (native, or web/webmcp-shim.js), and logs each
// result. Open the app with `?webmcp=harness` to run it. The outcome is in
// `window.meshmallowHarness` and `<html data-webmcp-harness>` for scripts.

const results = [];
let resolveDone;
const done = new Promise((resolve) => { resolveDone = resolve; });
globalThis.meshmallowHarness = { results, done };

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

async function call(tools, name, input) {
  const tool = tools.find((candidate) => candidate.name === name);
  if (!tool) throw new Error(`${name} is not registered`);
  return parse(await document.modelContext.executeTool(tool, input));
}

function registered() {
  if (globalThis.meshmallowWebMcp) return Promise.resolve(globalThis.meshmallowWebMcp);
  return new Promise((resolve) => {
    addEventListener("meshmallow:webmcp", (event) => resolve(event.detail), { once: true });
  });
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function run() {
  const announced = await registered();
  log("tools registered", announced.tools.length > 0, announced);
  const tools = await document.modelContext.getTools();
  log("getTools", tools.length >= 2, tools.map(({ name, title, annotations }) => ({ name, title, annotations })));

  const pong = await call(tools, "ping", { message: "hello from the harness" });
  log("ping", pong.reply === "pong" && pong.echo === "hello from the harness", pong);

  try {
    await call(tools, "ping", { message: 42 });
    log("ping rejects bad input", false, "resolved");
  } catch (error) {
    log("ping rejects bad input", true, String(error.message || error));
  }

  // The bracket regenerates in WebAssembly shortly after startup; the tool
  // reports it once the CAD host has delivered the result.
  let info;
  for (let attempt = 0; attempt < 120; attempt += 1) {
    info = await call(tools, "get_scene_info", { include_objects: false });
    if (info.parts.every((part) => part.up_to_date)) break;
    await sleep(250);
  }
  log("get_scene_info", info.counts.objects > 0 && info.parts.every((part) => part.up_to_date), info);

  const full = await call(tools, "get_scene_info", {});
  log("get_scene_info objects", Array.isArray(full.objects) && full.objects.length === full.counts.objects,
      full.objects.map(({ name, kind }) => `${name} (${kind})`));
}

let panel;
function render() {
  if (!document.body) return;
  if (!panel) {
    panel = document.createElement("div");
    panel.id = "webmcp-harness";
    panel.style.cssText =
      "position:fixed;right:12px;top:56px;z-index:20;width:300px;padding:8px 10px;" +
      "border:1px solid #303237;border-radius:6px;background:#1b1c1fee;color:#abadb4;" +
      "font:12px/1.5 ui-monospace,Menlo,monospace;pointer-events:none";
    document.body.append(panel);
  }
  const source = globalThis.meshmallowWebMcpShim ? "test shim" : "native";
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
