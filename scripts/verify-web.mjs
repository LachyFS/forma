#!/usr/bin/env node
// Load web/dist in a real Chrome and check the browser build of Supersolid
// end to end, saving screenshots and a JSON report:
//
//   1. startup: the Studio window up, the bracket regenerated, the first
//      viewport frame drawn (timed);
//   2. the three shading modes: Material Preview (the default), Solid and
//      Rendered, a screenshot each, at the native window's logical size so
//      they compare with `supersolid --ui-capture DIR workspace solid-mode
//      rendered-object-tab`;
//   3. viewport frame times while orbiting in Material Preview and Solid,
//      and the Rendered sample rate;
//   4. an agent session through WebMCP (`document.modelContext`, native or
//      web/webmcp-shim.js): add a sphere, apply a material preset, undo and
//      redo, a failing transaction, Rendered shading and render_viewport_png;
//   5. reload: the autosave in IndexedDB brings the agent's sphere back;
//   6. files through the Studio's commands: Save (a download), Open and
//      Import OBJ (the file input), Export OBJ, STL and STEP (downloads),
//      and the exported STL and STEP imported back; two files of one name
//      through stand-ins for Chrome's file pickers;
//   7. what the autosave protects: a restored session is not replaced without
//      asking, an orbit stores only the view, and curves drawn in Draw mode
//      are stored;
//   8. a session that does not open is kept and offered as a download;
//   9. a session that cannot be read is not written over;
//  10. an agent and the user at once: a stroke in Sculpt mode holds off an
//      agent's edit and undo, and the undo tool reports the stroke it takes
//      back;
//  11. two tabs: turning the view in one leaves the newer session of the
//      other alone, an edit keeps the other's work apart, and once that tab
//      is closed its work is offered as a download.
//
// No npm dependencies: it serves web/dist itself and drives Chrome over the
// DevTools protocol with Node's built-in WebSocket (Node 22 or later).
//
//   node scripts/verify-web.mjs [--out DIR] [--label NAME] [--size 1512x960]
//                               [--scale 2] [--native-webmcp] [--harness]
//                               [--headed] [--chrome PATH] [--quick]
//                               [--steps 7,8] [--webgl | --no-gpu]
//
// --native-webmcp starts Chrome with --enable-features=WebMCP and skips the
// shim, so the tools register with the browser's own document.modelContext,
// and also lists and calls them through the DevTools WebMCP domain as an
// agent connected over CDP would. --harness also runs web/webmcp-harness.js.
// --steps runs only these steps after startup; 4 to 6 build on each other.
// --quick stops after the shading screenshots. --webgl hides WebGPU: the UI
// falls back to WebGL2 and the check expects the viewport to report that it
// needs WebGPU. --no-gpu hides both and expects the page's error.
import { spawn } from "node:child_process";
import { createReadStream, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { extname, join, normalize, resolve } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { inflateSync } from "node:zlib";

const args = process.argv.slice(2);
const flag = (name) => args.includes(name);
const option = (name, fallback) => {
  const index = args.indexOf(name);
  return index >= 0 ? args[index + 1] : fallback;
};

const root = resolve(new URL("..", import.meta.url).pathname);
const dist = join(root, "web", "dist");
const out = resolve(option("--out", join(tmpdir(), "supersolid-web")));
const chrome = option("--chrome", process.env.CHROME ?? ({
  darwin: "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
  win32: "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
}[process.platform] ?? "google-chrome"));
const nativeWebMcp = flag("--native-webmcp");
const harness = flag("--harness");
const label = option("--label", nativeWebMcp ? "native-webmcp" : "web");
const [width, height] = option("--size", "1512x960").split("x").map(Number);
const scale = Number(option("--scale", "1"));
const quick = flag("--quick");
const only = option("--steps", null)?.split(",").map(Number);
const runs = (step) => !only || only.includes(step);
mkdirSync(out, { recursive: true });

if (!existsSync(join(dist, "index.html"))) {
  console.error("web/dist is missing; run scripts/build-web.sh first");
  process.exit(1);
}

// A static server with the MIME types the page needs.
const types = { ".html": "text/html; charset=utf-8", ".js": "text/javascript", ".wasm": "application/wasm" };
const server = createServer((request, response) => {
  const path = normalize(decodeURIComponent(new URL(request.url, "http://x").pathname));
  const file = join(dist, path.endsWith("/") ? `${path}index.html` : path);
  if (!file.startsWith(dist) || !existsSync(file) || !statSync(file).isFile()) {
    response.writeHead(404).end();
    return;
  }
  response.writeHead(200, { "Content-Type": types[extname(file)] ?? "application/octet-stream" });
  createReadStream(file).pipe(response);
});
await new Promise((ready) => server.listen(0, "127.0.0.1", ready));
const query = harness ? "?webmcp=harness" : nativeWebMcp ? "" : "?webmcp=shim";
const url = `http://127.0.0.1:${server.address().port}/${query}`;

const profile = mkdtempSync(join(tmpdir(), "supersolid-chrome-"));
const features = [
  ...(nativeWebMcp ? ["WebMCP"] : []),
  // Linux Chrome exposes WebGPU only on Vulkan.
  ...(process.platform === "linux" ? ["Vulkan", "VulkanFromANGLE", "DefaultANGLEVulkan"] : []),
];
const headlessLinux = process.platform === "linux" && !flag("--headed");
const chromeArgs = [
  `--user-data-dir=${profile}`,
  "--remote-debugging-port=0",
  "--no-first-run",
  "--no-default-browser-check",
  `--window-size=${width},${height}`,
  // Emulating a device scale factor alone leaves the canvas's
  // device-pixel-content-box at the real one, so GPUI would lay out at half
  // size; forcing it on the browser keeps both in step.
  `--force-device-scale-factor=${scale}`,
  "--hide-scrollbars",
  // A headed window behind others would otherwise get throttled frames.
  "--disable-backgrounding-occluded-windows",
  "--disable-renderer-backgrounding",
  "--disable-background-timer-throttling",
  "--enable-unsafe-webgpu",
  "--enable-gpu",
  "--ignore-gpu-blocklist",
  ...(process.platform === "darwin" ? ["--use-angle=metal"] : []),
  // Linux compositors throttle frame callbacks for covered windows, so a
  // headed run there would orbit at about 1 fps without these.
  ...(process.platform === "linux"
    ? ["--use-angle=vulkan", "--disable-gpu-vsync", "--disable-frame-rate-limit"]
    : []),
  // Without a display there is no window to make a Vulkan surface for, and
  // trying to ends the GPU process.
  ...(headlessLinux ? ["--disable-vulkan-surface"] : []),
  ...(features.length ? [`--enable-features=${features.join(",")}`] : []),
  ...(flag("--headed") ? [] : ["--headless=new"]),
  // Headless Chrome has no window for Vulkan to present to. Without this its
  // GPU process fails on Linux, and the page gets neither WebGPU nor WebGL2.
  // WebGPU then runs, but its canvas stays blank in the page's screenshots.
  ...(process.platform === "linux" && !flag("--headed") ? ["--disable-vulkan-surface"] : []),
  "about:blank",
];
const browser = spawn(chrome, chromeArgs, { stdio: ["ignore", "ignore", "pipe"] });
let browserLog = "";
browser.stderr.on("data", (chunk) => { browserLog += chunk; });

async function cleanup() {
  browser.kill();
  server.close();
  await sleep(300);
  rmSync(profile, { recursive: true, force: true });
}

const report = { url, size: { width, height, scale }, steps: [] };
const check = (step, ok, detail) => {
  report.steps.push({ step, ok: !!ok, ...(detail === undefined ? {} : { detail }) });
  const at = (performance.now() / 1000).toFixed(1);
  console.error(`${ok ? "PASS" : "FAIL"} ${at} s ${step}${detail === undefined ? "" : ` ${JSON.stringify(detail).slice(0, 300)}`}`);
  return ok;
};
// How much of a PNG differs from its neighbouring pixels, 0 to 1: under 0.01
// for a page whose canvas was never drawn, over 0.02 for any view of the Studio.
const pngDetail = (png) => {
  const chunks = [];
  for (let at = 8; at < png.length; at += png.readUInt32BE(at) + 12) {
    if (png.toString("latin1", at + 4, at + 8) === "IDAT") chunks.push(png.subarray(at + 8, at + 8 + png.readUInt32BE(at)));
  }
  const filtered = inflateSync(Buffer.concat(chunks));
  return filtered.reduce((count, byte) => count + (byte ? 1 : 0), 0) / filtered.length;
};
const stats = (values) => {
  if (!values.length) return null;
  const sorted = [...values].sort((a, b) => a - b);
  const pick = (q) => sorted[Math.min(sorted.length - 1, Math.floor(q * sorted.length))];
  const mean = values.reduce((sum, value) => sum + value, 0) / values.length;
  return { count: values.length, mean: +mean.toFixed(1), p50: +pick(0.5).toFixed(1), p95: +pick(0.95).toFixed(1), max: +sorted.at(-1).toFixed(1) };
};

try {
  // Chrome writes the port it picked to DevToolsActivePort.
  let port;
  // A fresh profile can take more than 10 s to start on Linux.
  for (let attempt = 0; attempt < 300 && !port; attempt += 1) {
    const file = join(profile, "DevToolsActivePort");
    if (existsSync(file)) port = readFileSync(file, "utf8").split("\n")[0];
    else await sleep(100);
  }
  if (!port) throw new Error(`Chrome did not start:\n${browserLog}`);
  const targets = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
  const page = targets.find((target) => target.type === "page");
  const version = await (await fetch(`http://127.0.0.1:${port}/json/version`)).json();
  report.chrome = version.Browser;

  const socket = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((open, fail) => { socket.onopen = open; socket.onerror = fail; });
  let nextId = 0;
  const pending = new Map();
  const consoleLines = [];
  const webmcpEvents = [];
  const fileChoosers = [];
  socket.onmessage = ({ data }) => {
    const message = JSON.parse(data);
    if (message.id !== undefined) {
      const waiter = pending.get(message.id);
      pending.delete(message.id);
      if (message.error) waiter.fail(new Error(JSON.stringify(message.error)));
      else waiter.done(message.result);
    } else if (message.method === "Runtime.consoleAPICalled") {
      const text = message.params.args.map((arg) => arg.value ?? arg.description ?? arg.type).join(" ");
      consoleLines.push({ level: message.params.type, text });
    } else if (message.method === "Runtime.exceptionThrown") {
      const details = message.params.exceptionDetails;
      consoleLines.push({ level: "exception", text: details.exception?.description ?? details.text });
    } else if (message.method === "Log.entryAdded") {
      const { level, text, url: source } = message.params.entry;
      consoleLines.push({ level: level === "error" ? "error" : level, text: `${text}${source ? ` (${source})` : ""}` });
    } else if (message.method === "Page.fileChooserOpened") {
      fileChoosers.push(message.params);
    } else if (message.method?.startsWith("WebMCP.")) {
      webmcpEvents.push(message);
    }
  };
  // Every DevTools call times out, so a page whose main thread is stuck
  // fails the run with a message instead of hanging it.
  const send = (method, params = {}, timeout = 90_000) => new Promise((done, fail) => {
    const id = ++nextId;
    const timer = setTimeout(() => {
      pending.delete(id);
      fail(new Error(`${method} got no answer in ${timeout / 1000} s (the page may be stuck)`));
    }, timeout);
    pending.set(id, {
      done: (value) => { clearTimeout(timer); done(value); },
      fail: (error) => { clearTimeout(timer); fail(error); },
    });
    socket.send(JSON.stringify({ id, method, params }));
  });
  const evaluate = async (expression, awaitPromise = false) => {
    const { result, exceptionDetails } = await send("Runtime.evaluate", { expression, awaitPromise, returnByValue: true });
    if (exceptionDetails) throw new Error(exceptionDetails.exception?.description ?? exceptionDetails.text);
    return result.value;
  };
  const screenshot = async (name) => {
    // The whole app is one WebGPU canvas, which headless Chrome on Linux
    // leaves out of its screenshots.
    const data = headlessLinux
      ? (await evaluate(`new Promise((done) => requestAnimationFrame(() =>
          done(document.querySelector("canvas")?.toDataURL().split(",")[1] ?? "")))`, true))
      : (await send("Page.captureScreenshot", { format: "png" })).data;
    const path = join(out, `${label}-${name}.png`);
    const png = Buffer.from(data, "base64");
    writeFileSync(path, png);
    report.screenshots = [...(report.screenshots ?? []), path];
    if (pngDetail(png) < 0.01) report.blank = [...(report.blank ?? []), name];
    return path;
  };
  // A tool call straight into the app (window.supersolid), for setup and
  // polling; the agent scenario below goes through document.modelContext.
  const direct = (name, input = {}) => evaluate(
    `window.supersolid.callTool(${JSON.stringify(name)}, ${JSON.stringify(input)})`, true);
  // A tool call the way an in-page agent makes it.
  const agent = async (name, input = {}) => {
    const output = await evaluate(`(async () => {
      const tools = await document.modelContext.getTools();
      const tool = tools.find((tool) => tool.name === ${JSON.stringify(name)});
      if (!tool) throw new Error(${JSON.stringify(`${name} is not registered`)});
      return document.modelContext.executeTool(tool, ${JSON.stringify(input)});
    })()`, true);
    return typeof output === "string" ? JSON.parse(output) : output;
  };
  // A failing tool resolves to { ok: false, error } (Chrome would hide a
  // rejection's message from the agent).
  const agentError = async (name, input) => {
    try {
      const output = await agent(name, input);
      return output?.ok === false ? String(output.error) : null;
    } catch (error) {
      return String(error.message ?? error);
    }
  };
  // Wait until the viewport shows the current scene and view, finished.
  const settle = async (timeout = 60_000) => {
    const started = Date.now();
    let info;
    while (Date.now() - started < timeout) {
      info = await direct("get_scene_info", { include_objects: false });
      if (info.viewport.error || (info.viewport.settled && info.stats.pending_parts === 0 && !info.viewport.cad_busy)) break;
      await sleep(100);
    }
    // One more beat for GPUI to paint the delivered frame.
    await sleep(250);
    return { ms: Date.now() - started, viewport: info?.viewport, pending: info?.stats.pending_parts };
  };
  const renderStats = () => evaluate("JSON.parse(JSON.stringify(globalThis.supersolidRenderStats ?? null))");
  // Orbit the viewport with a middle-button drag (as in the native app) for
  // `ms`, then report the frames
  // the renderer delivered meanwhile and the page's animation frame gaps.
  const orbit = async (ms) => {
    const before = await renderStats();
    await evaluate(`(() => {
      const gaps = []; let last = performance.now(); let running = true;
      const tick = (now) => { gaps.push(now - last); last = now; if (running) requestAnimationFrame(tick); };
      requestAnimationFrame(tick);
      globalThis.__orbitProbe = { gaps, stop: () => { running = false; } };
    })()`);
    const at = { x: Math.round(width * 0.5), y: Math.round(height * 0.5) };
    await send("Input.dispatchMouseEvent", { type: "mouseMoved", ...at });
    await send("Input.dispatchMouseEvent", { type: "mousePressed", ...at, button: "middle", buttons: 4, clickCount: 1 });
    const started = Date.now();
    let step = 0;
    while (Date.now() - started < ms) {
      step += 1;
      const x = at.x + Math.round(Math.sin(step / 20) * 220);
      const y = at.y + Math.round(Math.cos(step / 31) * 40);
      await send("Input.dispatchMouseEvent", { type: "mouseMoved", x, y, button: "middle", buttons: 4 });
      await sleep(16);
    }
    await send("Input.dispatchMouseEvent", { type: "mouseReleased", ...at, button: "middle", buttons: 0, clickCount: 1 });
    const elapsed = Date.now() - started;
    const gaps = await evaluate("(() => { globalThis.__orbitProbe.stop(); return globalThis.__orbitProbe.gaps.slice(1); })()");
    const after = await renderStats();
    const since = before?.last?.at ?? 0;
    const recent = (after?.recent ?? []).filter(([, at]) => at > since);
    const frames = recent.map(([frameMs]) => frameMs);
    return {
      seconds: +(elapsed / 1000).toFixed(2),
      moves: step,
      viewportFrames: (after?.frames ?? 0) - (before?.frames ?? 0),
      viewportFps: +(((after?.frames ?? 0) - (before?.frames ?? 0)) / (elapsed / 1000)).toFixed(1),
      viewportFrameMs: stats(frames),
      // Rendering plus readback; the rest of a frame is preparing the image.
      gpuAndReadbackMs: stats(recent.map(([, , gpu]) => gpu)),
      pageFrameGapMs: stats(gaps),
      size: after?.last ? `${after.last.width}x${after.last.height}` : null,
    };
  };

  await send("Runtime.enable");
  await send("Log.enable");
  await send("Page.enable");
  await send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: scale, mobile: false });
  if (flag("--webgl") || flag("--no-gpu")) {
    const hideWebGl2 = `const getContext = HTMLCanvasElement.prototype.getContext;
      HTMLCanvasElement.prototype.getContext = function (type, ...rest) {
        return type === "webgl2" ? null : getContext.call(this, type, ...rest);
      };`;
    await send("Page.addScriptToEvaluateOnNewDocument", {
      source: `delete Navigator.prototype.gpu; ${flag("--no-gpu") ? hideWebGl2 : ""}`,
    });
  }

  // 1. Startup.
  const boot = async () => {
    const started = Date.now();
    let state = null;
    for (let waited = 0; waited < 120_000 && !state; waited += 100) {
      state = await evaluate("document.documentElement?.dataset.supersolid ?? null");
      if (!state) await sleep(100);
      if (waited % 5000 === 0) console.error(`  waiting for the page: ${Math.round((Date.now() - started) / 1000)} s`);
    }
    const shown = Date.now() - started;
    if (state !== "running") return { state, shownMs: shown };
    for (let waited = 0; waited < 30_000; waited += 100) {
      if (await evaluate("typeof window.supersolid?.callTool === 'function'")) break;
      await sleep(100);
    }
    const settled = await settle(120_000);
    return { state, shownMs: shown, readyMs: Date.now() - started, viewport: settled.viewport };
  };
  // When the tools are announced, note the time and the page state, and
  // call one at once: it should wait for the Studio, then answer.
  await send("Page.addScriptToEvaluateOnNewDocument", { source: `
    addEventListener("supersolid:webmcp", (event) => {
      const early = globalThis.supersolidEarly = {
        toolsAtMs: Math.round(performance.now()),
        tools: event.detail.tools.length,
        state: document.documentElement?.dataset.supersolid ?? null,
      };
      window.supersolid.callTool("get_scene_info", { include_objects: false }).then(
        (info) => { early.answeredAtMs = Math.round(performance.now()); early.objects = info.stats.objects; },
        (error) => { early.error = String(error.message ?? error); });
    }, { once: true });
  ` });
  await send("Page.navigate", { url });
  const startup = await boot();
  report.startup = startup;
  report.gpu = await evaluate(`(async () => {
    const canvas = document.querySelector("body > canvas");
    const canvasApi = canvas ? (canvas.getContext("webgpu") ? "webgpu" : "webgl2") : null;
    if (!navigator.gpu) return { canvasApi, webgpu: false };
    const adapter = await navigator.gpu.requestAdapter();
    const info = adapter?.info ?? {};
    return { canvasApi, webgpu: !!adapter, vendor: info.vendor, architecture: info.architecture };
  })()`, true);
  if (flag("--no-gpu")) {
    check("page explains missing WebGPU", startup.state === "failed");
    await screenshot("no-gpu");
    throw Object.assign(new Error("done"), { done: true });
  }
  check("Studio running", startup.state === "running", startup);
  if (flag("--webgl")) {
    // The UI runs on WebGL2; the viewport renderer needs WebGPU and says so.
    check("viewport reports that it needs WebGPU", /GPU renderer/.test(startup.viewport?.error ?? ""), startup.viewport);
    await screenshot("webgl");
    throw Object.assign(new Error("done"), { done: true });
  }
  check("viewport drew its first frame", startup.viewport?.settled && !startup.viewport?.error, startup.viewport);
  report.early = await evaluate("globalThis.supersolidEarly ?? null");
  check("tools register before the Studio is up, and an early call waits for it",
    report.early?.tools >= 29 && report.early.state !== "running" && report.early.objects > 0, report.early);

  if (harness) {
    // The harness edits the scene (and undoes it) as soon as the page is up;
    // let it finish first. It leaves the Torus selected.
    const result = await evaluate(`(async () => {
      for (let i = 0; i < 400 && !globalThis.supersolidHarness; i++) await new Promise(r => setTimeout(r, 50));
      if (!globalThis.supersolidHarness) return null;
      const passed = await globalThis.supersolidHarness.done;
      return { passed, results: globalThis.supersolidHarness.results.map(({ step, ok }) => ({ step, ok })) };
    })()`, true);
    check("harness passed", result?.passed, result);
    await settle();
  }

  // 2. Shading modes at the default view.
  if (runs(2)) {
    await screenshot("material-preview");
    await direct("set_view", { shading: "solid" });
    const solid = await settle();
    check("Solid settles", solid.viewport?.settled && solid.viewport.mode === "solid", solid);
    await screenshot("solid");
    const renderedStart = await renderStats();
    await direct("set_view", { shading: "rendered" });
    const rendered = await settle(120_000);
    const renderedEnd = await renderStats();
    const sampleRecent = (renderedEnd?.recent ?? [])
      .filter(([, at]) => at > (renderedStart?.last?.at ?? 0));
    const sampleFrames = sampleRecent.map(([ms]) => ms);
    report.rendered = {
      secondsToTarget: +(rendered.ms / 1000).toFixed(2),
      samples: rendered.viewport?.samples,
      target: rendered.viewport?.target_samples,
      frameMs: stats(sampleFrames),
      gpuAndReadbackMs: stats(sampleRecent.map(([, , gpu]) => gpu)),
      size: renderedEnd?.last ? `${renderedEnd.last.width}x${renderedEnd.last.height}` : null,
    };
    check("Rendered reaches its sample target", rendered.viewport?.settled && rendered.viewport.mode === "rendered", report.rendered);
    await screenshot("rendered");
    await direct("set_view", { shading: "material_preview" });
    await settle();
  }

  if (!quick) {
    // The untouched startup scene, for the Open check further down.
    const pristine = await direct("save_scene_json");

    // 3. Frame times while orbiting.
    if (runs(3)) {
      report.frames = {};
      report.frames.materialPreview = await orbit(3000);
      await settle();
      await direct("set_view", { shading: "solid" });
      await settle();
      report.frames.solid = await orbit(3000);
      await direct("set_view", { shading: "material_preview" });
      await settle();
      await direct("frame_all");
      await settle();
      check("orbiting draws frames", report.frames.materialPreview.viewportFrames >= 3 && report.frames.solid.viewportFrames >= 3, report.frames);
    }

    // 4. An agent session through document.modelContext.
    if (runs(4)) {
      const tools = await evaluate(`document.modelContext.getTools().then((tools) =>
        tools.map(({ name, annotations }) => ({ name, annotations })))`, true);
      report.tools = tools.map((tool) => tool.name);
      check("WebMCP lists every tool", tools.length >= 29, report.tools);
      check("read tools are marked read-only",
        tools.find((tool) => tool.name === "get_scene_info")?.annotations?.readOnlyHint === true &&
        tools.find((tool) => tool.name === "add")?.annotations?.readOnlyHint === false);
      const before = await agent("get_scene_info", { include_objects: false });
      const added = await agent("add", { kind: "sphere", name: "Agent Sphere", at: [1.35, 0.4, 1.45], size: 0.8 });
      check("add a sphere", added.ok && added.outcome.name === "Agent Sphere" && added.selection.active?.name === "Agent Sphere", added);
      await settle();
      await screenshot("agent-added");
      const material = await agent("material", { target: "Agent Sphere", preset: "gold" });
      check("apply the gold preset", material.ok, material.outcome);
      const object = await agent("get_object", { target: "Agent Sphere" });
      const metal = object.materials?.[0]?.material?.base_metalness;
      check("the sphere is metallic now", metal > 0.5, { base_metalness: metal });
      await settle();
      await screenshot("agent-gold");
      const undone = await agent("undo");
      const plain = await agent("get_object", { target: "Agent Sphere" });
      const redone = await agent("redo");
      check("undo and redo step over the material edit",
        undone.changed && redone.changed && plain.materials?.[0]?.material?.base_metalness < 0.5);
      const failingBatch = { ops: [
        { op: "add", kind: "cube", name: "Never" },
        { op: "set", target: "Missing object", values: { visible: false } },
      ] };
      const failure = await agentError("run_batch", failingBatch);
      const after = await agent("get_scene_info", { include_objects: false });
      check("a failing batch changes nothing and says why",
        !!failure?.includes("op 1") && after.stats.objects === before.stats.objects + 1, failure);
      const rejected = await agentError("set", { target: "Agent Sphere", values: { "material.sparkle": 1 } });
      check("unknown fields are rejected", !!rejected, rejected);
      await agent("set_view", { shading: "rendered" });
      const image = await agent("render_viewport_png", { max_size: 768, samples: 64, timeout_ms: 60_000 });
      if (image.image?.startsWith("data:image/png;base64,")) {
        writeFileSync(join(out, `${label}-agent-render_viewport_png.png`), Buffer.from(image.image.split(",")[1], "base64"));
      }
      check("render_viewport_png returns a PNG", image.image?.startsWith("data:image/png;base64,") && image.width <= 768 && image.mode === "rendered",
        { width: image.width, height: image.height, samples: image.samples, settled: image.settled, bytes: image.bytes });
      await screenshot("agent-rendered");
      // Geometry nodes: the scatter preset evaluates in the browser.
      await agent("set_view", { shading: "material_preview" });
      const scatter = await agent("add_geometry_nodes", { target: "Agent Sphere", preset: "scatter_on_surface" });
      const graph = await agent("get_node_graph", { target: "Agent Sphere" });
      const scatterFaces = graph.result?.faces;
      check("geometry nodes scatter evaluates", scatter.ok && scatterFaces > 1000 && !graph.error,
        { notes: scatter.outcome?.notes ?? scatter.notes, result: graph.result, error: graph.error });
      await settle();
      await screenshot("agent-geometry-nodes");
      // glTF: export the scene and import it back, both in WebAssembly.
      const exported = await agent("export_gltf", { format: "glb" });
      const glb = exported.data ?? "";
      const imported = glb ? await agent("import_gltf", { data: glb, name: "roundtrip.glb" }) : {};
      check("glTF export and import round trip",
        glb.startsWith("Z2xURg") && imported.ok && imported.objects?.length > 0,
        { bytes: Math.floor(glb.length * 3 / 4), imported: imported.objects?.length, notes: imported.notes });
      await agent("undo");
      await agent("undo");
      await settle();
      const log = await evaluate("(globalThis.supersolidAgentLog ?? []).map(({ tool, ok, mutated }) => ({ tool, ok, mutated }))");
      report.agentLog = log;
      check("every agent call is in the log", log.length >= 10 && log.some((call) => call.tool === "add" && call.mutated));

      // Cancelling: restart the accumulation, ask for every sample, abort
      // after 100 ms. The call rejects with the signal's reason and stops (it
      // never reaches the agent log). Once through WebMCP, once through
      // window.supersolid.callTool, which has no abort handling of its own.
      report.cancel = await evaluate(`(async () => {
        const tools = await document.modelContext.getTools();
        const tool = tools.find((tool) => tool.name === "render_viewport_png");
        const input = { samples: 128, timeout_ms: 60000 };
        const logged = () => (globalThis.supersolidAgentLog ?? []).filter((call) => call.tool === "render_viewport_png").length;
        const attempt = async (run) => {
          await window.supersolid.callTool("set_view", { shading: "solid" });
          await window.supersolid.callTool("set_view", { shading: "rendered" });
          const before = logged();
          const controller = new AbortController();
          const started = performance.now();
          setTimeout(() => controller.abort(), 100);
          try {
            await run(controller.signal);
            return { rejected: false };
          } catch (error) {
            const ms = Math.round(performance.now() - started);
            await new Promise((resolve) => setTimeout(resolve, 300));
            return { rejected: true, name: error.name, ms, logged: logged() - before };
          }
        };
        return {
          webmcp: await attempt((signal) => document.modelContext.executeTool(tool, input, { signal })),
          direct: await attempt((signal) => window.supersolid.callTool("render_viewport_png", input, { signal })),
        };
      })()`, true);
      const cancelled = (result) => result?.rejected && result.name === "AbortError" && result.ms < 1500 && result.logged === 0;
      check("aborting a tool call cancels it", cancelled(report.cancel?.webmcp) && cancelled(report.cancel?.direct), report.cancel);
      await agent("set_view", { shading: "material_preview" });
      await settle();

      // The DevTools WebMCP domain: an agent connected over CDP.
      if (nativeWebMcp) {
        try {
          await send("WebMCP.enable");
          const waitFor = async (find) => {
            for (let attempt = 0; attempt < 200; attempt += 1) {
              const found = find();
              if (found) return found;
              await sleep(50);
            }
            return null;
          };
          await waitFor(() => webmcpEvents.find((event) => event.method === "WebMCP.toolsAdded"));
          const listed = webmcpEvents.filter((event) => event.method === "WebMCP.toolsAdded").flatMap((event) => event.params.tools);
          const tool = listed.find((candidate) => candidate.name === "get_selection");
          const { invocationId } = await send("WebMCP.invokeTool", {
            frameId: tool.frameId,
            ...(tool.toolId ? { toolId: tool.toolId } : { toolName: tool.name }),
            input: {},
          });
          const response = await waitFor(() => webmcpEvents.find((event) =>
            event.method === "WebMCP.toolResponded" && event.params.invocationId === invocationId));
          const output = response?.params.output;
          const result = typeof output === "string" ? JSON.parse(output) : output;
          report.devtools = { tools: listed.length, status: response?.params.status, selection: result?.active?.name };
          check("DevTools WebMCP domain lists and calls the tools", listed.length >= 29 && response?.params.status === "Completed", report.devtools);
          // A failing call completes with { ok: false, error } as its output.
          const batch = listed.find((candidate) => candidate.name === "run_batch");
          const failed = await send("WebMCP.invokeTool", {
            frameId: batch.frameId,
            ...(batch.toolId ? { toolId: batch.toolId } : { toolName: batch.name }),
            input: failingBatch,
          });
          const failedResponse = await waitFor(() => webmcpEvents.find((event) =>
            event.method === "WebMCP.toolResponded" && event.params.invocationId === failed.invocationId));
          const failedOutput = failedResponse?.params.output;
          const message = (typeof failedOutput === "string" ? JSON.parse(failedOutput) : failedOutput)?.error;
          report.devtools.error = { status: failedResponse?.params.status, message };
          check("DevTools WebMCP domain reports a tool's error", /op 1 \(set\)/.test(message ?? ""), report.devtools.error);
        } catch (error) {
          check("DevTools WebMCP domain lists and calls the tools", false, String(error.message ?? error));
        }
      }
    }

    const reload = async () => {
      await send("Page.reload", { ignoreCache: false });
      const started = Date.now();
      for (let waited = 0; waited < 10_000; waited += 100) {
        if (await evaluate("document.documentElement?.dataset.supersolid ?? null") === null) break;
        await sleep(100);
      }
      return { ...(await boot()), totalMs: Date.now() - started };
    };

    // 5. Reload: the autosave restores the agent's work.
    if (runs(5)) {
      await sleep(2500);
      const restarted = await reload();
      report.restart = restarted;
      const restored = await direct("get_scene_info", {});
      const sphere = restored.objects?.find((object) => object.name === "Agent Sphere");
      check("reload restores the autosave", restarted.state === "running" && !!sphere, { objects: restored.stats?.objects, project: restored.project });
      await screenshot("restored");
    }

    // For the steps that use the keyboard, the pointer and files.
    const downloads = join(out, `${label}-downloads`);
    rmSync(downloads, { recursive: true, force: true });
    mkdirSync(downloads, { recursive: true });
    const inputs = join(out, `${label}-inputs`);
    mkdirSync(inputs, { recursive: true });
    writeFileSync(join(inputs, "Other study.supersolid"), JSON.stringify(pristine.scene));
    writeFileSync(join(inputs, "Tetra.obj"), [
      "o Tetra", "v 0 0 0", "v 0.8 0 0", "v 0 0 0.8", "v 0 0.8 0",
      "f 1 3 2", "f 1 2 4", "f 1 4 3", "f 2 3 4", "",
    ].join("\n"));
    await send("Browser.setDownloadBehavior", { behavior: "allow", downloadPath: downloads });
    await send("Page.setInterceptFileChooserDialog", { enabled: true });
    await evaluate("(globalThis.supersolidFiles ??= { written: [] }).download = true");
    const written = () => evaluate("globalThis.supersolidFiles.written.length");
    const key = async (keyName, code, keyCode, modifiers = 0) => {
      const base = { key: keyName, code, windowsVirtualKeyCode: keyCode, nativeVirtualKeyCode: keyCode, modifiers };
      await send("Input.dispatchKeyEvent", { type: "rawKeyDown", ...base });
      await send("Input.dispatchKeyEvent", { type: "keyUp", ...base });
      await sleep(150);
    };
    const command = process.platform === "darwin" ? 4 : 2;
    const palette = async (text) => {
      await key("k", "KeyK", 75, command);
      await sleep(300);
      // GPUI's web text input reads key events; Input.insertText alone does
      // not reach it.
      for (const ch of text) {
        const code = ch === " " ? "Space" : /[a-z]/i.test(ch) ? `Key${ch.toUpperCase()}` : "";
        const keyCode = ch === " " ? 32 : ch.toUpperCase().charCodeAt(0);
        const shift = ch !== ch.toLowerCase() ? 8 : 0;
        const base = { key: ch, code, windowsVirtualKeyCode: keyCode, modifiers: shift };
        await send("Input.dispatchKeyEvent", { type: "keyDown", ...base, text: ch, unmodifiedText: ch });
        await send("Input.dispatchKeyEvent", { type: "keyUp", ...base });
      }
      await sleep(300);
      await key("Enter", "Enter", 13);
    };
    // Count choosers before the trigger: the chooser can open before the
    // key helper returns.
    const choose = async (trigger, path) => {
      const count = fileChoosers.length;
      await trigger();
      for (let i = 0; i < 100 && fileChoosers.length === count; i += 1) await sleep(100);
      if (fileChoosers.length === count) throw new Error("no file chooser opened");
      await send("DOM.setFileInputFiles", { files: [path], backendNodeId: fileChoosers.at(-1).backendNodeId });
    };
    const waitFor = async (test, timeout = 15_000) => {
      const started = Date.now();
      while (Date.now() - started < timeout) {
        const value = await test();
        if (value) return value;
        await sleep(150);
      }
      return null;
    };
    // What IndexedDB holds, with the scene's objects.
    const stored = () => evaluate(`(async () => {
      const wait = (request) => new Promise((done, fail) => {
        request.onsuccess = () => done(request.result);
        request.onerror = () => fail(request.error);
      });
      const db = await wait(indexedDB.open("supersolid", 1));
      const store = db.transaction("autosave").objectStore("autosave");
      const [keys, values] = await Promise.all([wait(store.getAllKeys()), wait(store.getAll())]);
      db.close();
      return Object.fromEntries(keys.map((key, index) => {
        const { bytes, ...rest } = values[index];
        let scene = null;
        try { scene = JSON.parse(new TextDecoder().decode(bytes)).scene; } catch {}
        return [key, { ...rest, size: bytes?.length ?? 0, camera: scene?.camera,
          objects: scene?.objects?.map((object) => ({ name: object.name, type: object.data.type,
            curves: object.data.sketch?.entities?.length })) }];
      }));
    })()`, true);
    const download = (extension) => readdirSync(downloads).find((name) => name.endsWith(extension));
    const mouse = (type, x, y, held = true) => send("Input.dispatchMouseEvent", {
      type, x, y, button: "left", buttons: held ? 1 : 0, clickCount: type === "mouseMoved" ? 0 : 1 });
    const click = async (x, y) => {
      await mouse("mouseMoved", x, y, false);
      await mouse("mousePressed", x, y);
      await mouse("mouseReleased", x, y, false);
      await sleep(150);
    };
    // Focus the window: a click on the status bar's hints, which does nothing.
    const focusPage = () => click(300, height - 10);
    const status = async () => (await direct("get_scene_info", { include_objects: false })).project.status;
    const names = async () => (await direct("get_scene_info", {})).objects.map((object) => object.name);
    // Run a step from a page with the keyboard focus. What goes wrong in it
    // fails that step and leaves the others to run.
    const step = async (number, name, run) => {
      if (!runs(number)) return;
      try {
        await focusPage();
        await run();
      } catch (error) {
        check(name, false, String(error.stack ?? error));
        await screenshot(`${name}-failed`);
      }
    };

    // 6. Files, through the Studio's own commands and the browser's file
    // input and downloads (File System Access pickers need a person).
    await step(6, "files", async () => {
      let count = await written();
      await key("s", "KeyS", 83, command);
      const saved = await waitFor(async () => (await written()) > count && download(".supersolid"));
      const savedScene = saved && JSON.parse(readFileSync(join(downloads, saved), "utf8"));
      check("Save downloads the project", savedScene?.format === "supersolid" &&
        JSON.stringify(savedScene).includes("Agent Sphere"), { file: saved });

      // A save the browser fails to write shows in the status bar.
      await evaluate(`globalThis.supersolidFiles.failWrites = "the disk is full (test)"`);
      await key("s", "KeyS", 83, command);
      const failedSave = await waitFor(async () => {
        const text = await status();
        return /^Could not save .*the disk is full/.test(text) && text;
      });
      await evaluate("globalThis.supersolidFiles.failWrites = null");
      check("a failed save shows in the status bar", !!failedSave, failedSave);
      const mark = await waitFor(async () => (await stored()).view?.unsaved);
      check("a failed save leaves the project unsaved", mark === true, mark);
      count = await written();
      await key("s", "KeyS", 83, command);
      await waitFor(async () => (await written()) > count);

      await choose(() => key("o", "KeyO", 79, command), join(inputs, "Other study.supersolid"));
      const opened = await waitFor(async () => {
        const info = await direct("get_scene_info", { include_objects: false });
        return info.project.name === "Other study" && info;
      });
      check("Open reads a picked .supersolid file", opened?.stats.objects === 6, opened?.project);

      await choose(() => palette("Import Wavefront OBJ"), join(inputs, "Tetra.obj"));
      const imported = await waitFor(async () => {
        const info = await direct("get_scene_info", {});
        return info.objects.find((object) => object.name.startsWith("Tetra")) && info;
      });
      check("Import OBJ adds the picked mesh", !!imported, imported?.objects.map((object) => object.name));
      // The opened file keeps the camera the orbit test left behind.
      await direct("frame_all", {});
      await settle();
      await screenshot("imported-obj");

      count = await written();
      await palette("Export Wavefront OBJ");
      const exported = await waitFor(async () => (await written()) > count && download(".obj"));
      const obj = exported && readFileSync(join(downloads, exported), "utf8");
      check("Export OBJ downloads the scene", !!obj && obj.includes("Tetra") && /\nf /.test(obj),
        { file: exported, bytes: obj?.length });

      count = await written();
      await palette("Export STL");
      await sleep(800);
      // The STL dialog asks for units and scope; Enter accepts it.
      if ((await written()) === count) await key("Enter", "Enter", 13);
      const stl = await waitFor(async () => (await written()) > count && download(".stl"));
      check("Export STL downloads the scene", !!stl, { file: stl, written: await evaluate("globalThis.supersolidFiles.written") });

      const objectCount = async () => (await direct("get_scene_info", { include_objects: false })).stats.objects;
      let before = await objectCount();
      if (stl) {
        // The STL import dialog asks for units first; Enter picks the file.
        await choose(async () => {
          await palette("Import STL");
          await sleep(800);
          await key("Enter", "Enter", 13);
        }, join(downloads, stl));
        const after = await waitFor(async () => {
          const objects = await objectCount();
          return objects > before && objects;
        });
        check("Import STL reads the exported file back", !!after, { before, after });
      }

      // STEP: export the bracket Part, then import the file it wrote.
      await direct("select", { targets: ["Bracket"] });
      count = await written();
      await palette("Export STEP");
      const step = await waitFor(async () => (await written()) > count && download(".step"), 30_000);
      check("Export STEP downloads the Part", !!step, { file: step });
      if (step) {
        before = await objectCount();
        await choose(() => palette("Import STEP"), join(downloads, step));
        const after = await waitFor(async () => {
          const objects = await objectCount();
          return objects > before && objects;
        }, 60_000);
        check("Import STEP adds a Part", !!after, { before, after });
      }
      await settle();
      await screenshot("files-done");

      // Two files called part.supersolid in different folders. Pickers need a
      // person, so stand-ins hand the page the handles.
      await key("s", "KeyS", 83, command);
      await waitFor(async () => /saved/i.test(await status()));
      await evaluate(`(() => {
        const file = (text) => {
          const self = { text };
          self.handle = {
            name: "part.supersolid",
            self,
            getFile: async () => new File([self.text], "part.supersolid"),
            isSameEntry: async (other) => other.self === self,
            queryPermission: async () => "granted",
            createWritable: async () => ({
              write: async (data) => { self.text = new TextDecoder().decode(data); },
              close: async () => {},
            }),
          };
          return self;
        };
        globalThis.verifyFiles = {
          first: file(${JSON.stringify(JSON.stringify(pristine.scene))}),
          second: file('{"format":"supersolid","version":999,"scene":{}}'),
          next: "first",
          picker: globalThis.showOpenFilePicker,
        };
        globalThis.showOpenFilePicker = async () => [verifyFiles[verifyFiles.next].handle];
        supersolidFiles.download = false;
      })()`);
      await key("o", "KeyO", 79, command);
      const part = await waitFor(async () => (await direct("get_scene_info", { include_objects: false })).project.name === "part");
      await direct("add", { kind: "cube", name: "Only in the first" });
      await key("s", "KeyS", 83, command);
      const inPlace = await waitFor(() => evaluate("verifyFiles.first.text.includes('Only in the first')"));
      check("Save writes to the file that was picked", part && inPlace);
      await evaluate("verifyFiles.next = 'second'");
      await key("o", "KeyO", 79, command);
      const refused = await waitFor(async () => /^Open failed/.test(await status()) && status());
      await direct("add", { kind: "cube", name: "After the failed open" });
      await key("s", "KeyS", 83, command);
      const after = await waitFor(() => evaluate("verifyFiles.first.text.includes('After the failed open')"));
      const second = await evaluate("verifyFiles.second.text");
      check("Save leaves another file of the same name alone", !!refused && after && second.includes("999"), { refused });
      // Two exports of one name, to different folders.
      await evaluate(`(() => {
        verifyFiles.savePicker = globalThis.showSaveFilePicker;
        globalThis.showSaveFilePicker = async () => verifyFiles[verifyFiles.next].handle;
      })()`);
      const exports = [];
      for (const next of ["first", "second"]) {
        await evaluate(`verifyFiles.next = "${next}"; verifyFiles.${next}.text = ""`);
        await palette("Export Wavefront OBJ");
        await waitFor(() => evaluate(`verifyFiles.${next}.text.includes("\\nf ")`));
        exports.push(await waitFor(async () => /^OBJ exported/.test(await status()) && status()));
      }
      check("messages name a file without the app's own folders",
        exports.every((text) => text === "OBJ exported · part.supersolid"), exports);
      await evaluate(`(() => {
        globalThis.showOpenFilePicker = verifyFiles.picker;
        globalThis.showSaveFilePicker = verifyFiles.savePicker;
        supersolidFiles.download = true;
      })()`);
    });

    // 7. What the autosave protects while the user works.
    await step(7, "sessions", async () => {
      await direct("add", { kind: "sphere", name: "Unsaved work", at: [0, 0.5, 0], size: 1 });
      await sleep(2500);
      await reload();
      await focusPage();
      // Chrome keeps Ctrl+N for itself.
      await palette("New project");
      await sleep(1000);
      await screenshot("restored-new-asks");
      await key("Escape", "Escape", 27);
      await sleep(500);
      const kept = await names();
      check("New asks before it replaces a restored session", kept.includes("Unsaved work"), kept);
      await sleep(2500);

      const whole = await stored();
      await orbit(400);
      const viewed = await waitFor(async () => {
        const now = await stored();
        return now.view?.size > 0 && now;
      });
      check("an orbit stores the view, not the scene again",
        viewed?.scene.saved === whole.scene.saved && viewed.view.of === whole.scene.saved && viewed.view.size < 4096,
        { scene: whole.scene.size, view: viewed?.view.size });

      // A line in Draw mode, without leaving it or moving the view. D draws
      // on what is under the pointer: here the ground.
      await mouse("mouseMoved", width * 0.05, height * 0.2, false);
      await key("d", "KeyD", 68);
      await sleep(1500);
      for (const [x, y] of [[0.4, 0.4], [0.5, 0.55], [0.6, 0.4]]) await click(width * x, height * y);
      await sleep(2500);
      const drawn = (await stored()).scene.objects.find((object) => object.type === "sketch");
      await screenshot("drawing");
      check("curves are stored while Draw mode is open", drawn?.curves >= 2, drawn);
      await key("Escape", "Escape", 27);
      await key("Escape", "Escape", 27);
      await palette("New project");
      await sleep(500);
      await key("Tab", "Tab", 9);
      await key("Enter", "Enter", 13);
      const renewed = await waitFor(async () => {
        const now = await names();
        return !now.includes("Unsaved work") && now;
      }, 5000);
      check("New replaces the project once that is confirmed", !!renewed, renewed ?? await names());
    });

    // 8. A stored session this page cannot open: one from a newer page.
    await step(8, "unopened", async () => {
      const put = (key, value) => evaluate(`new Promise((done, fail) => {
        const open = indexedDB.open("supersolid", 1);
        open.onsuccess = () => {
          const transaction = open.result.transaction("autosave", "readwrite");
          transaction.objectStore("autosave").put(${value}, ${JSON.stringify(key)});
          transaction.oncomplete = () => { open.result.close(); done(true); };
          transaction.onabort = () => fail(transaction.error);
        };
      })`, true);
      await sleep(2500);
      await put("scene", `{ name: "From tomorrow", saved: 12345,
        bytes: new TextEncoder().encode('{"format":"supersolid","version":999,"scene":{}}') }`);
      await reload();
      const unopened = await waitFor(async () => /^Your last session was not restored/.test(await status()) && status());
      await screenshot("not-restored");
      const files = await written();
      await key("Tab", "Tab", 9);
      await key("Enter", "Enter", 13);
      const copied = await waitFor(async () => (await written()) > files && download("(last session).supersolid"));
      check("a session this page cannot open can be downloaded",
        !!copied && readFileSync(join(downloads, copied), "utf8").includes("999"), copied);
      await direct("add", { kind: "cube", name: "Started afresh" });
      const replaced = await waitFor(async () => {
        const now = await stored();
        return now.scene.saved !== 12345 && now;
      });
      check("a session this page cannot open is kept",
        !!unopened && replaced?.["unopened-12345"]?.name === "From tomorrow", { unopened, keys: Object.keys(replaced ?? {}) });
    });

    // 9. A stored session that cannot be read at first.
    await step(9, "unread", async () => {
      await direct("add", { kind: "cube", name: "Before the trouble" });
      await sleep(2500);
      const { identifier } = await send("Page.addScriptToEvaluateOnNewDocument", { source: `
        globalThis.verifyBroken = true;
        const get = IDBObjectStore.prototype.get;
        IDBObjectStore.prototype.get = function (key) {
          if (globalThis.verifyBroken) throw new Error("the disk is busy (test)");
          return get.call(this, key);
        };` });
      await reload();
      const unread = await waitFor(async () => /could not be read/.test(await status()) && status());
      await direct("add", { kind: "cube", name: "Started without it" });
      await sleep(4000);
      const untouched = await stored();
      await screenshot("not-saved");
      check("a session that cannot be read is not written over",
        !!unread && untouched.scene.objects.some((object) => object.name === "Before the trouble"), { unread });
      await evaluate("globalThis.verifyBroken = false");
      await direct("add", { kind: "cube", name: "Tries again" });
      const both = await waitFor(async () => {
        const now = await stored();
        return now.scene.objects.some((object) => object.name === "Tries again") && now;
      });
      const setAside = Object.entries(both ?? {}).find(([key, value]) =>
        key.startsWith("unopened-") && value.objects?.some((object) => object.name === "Before the trouble"));
      check("once it can be read it is set aside and saving goes on", !!setAside, Object.keys(both ?? {}));
      await send("Page.removeScriptToEvaluateOnNewDocument", { identifier });
    });

    // 10. An agent and the user at once.
    await step(10, "together", async () => {
      await reload();
      await focusPage();
      await direct("new_scene", {});
      await direct("select", { targets: ["Sphere"] });
      await key("f", "KeyF", 70);
      await key("Tab", "Tab", 9, 2);
      await settle();
      const [x, y] = [width * 0.5, height * 0.5];
      const mesh = async () => {
        const { objects, meshes } = (await direct("save_scene_json")).scene.scene;
        const id = objects.find((object) => object.name === "Sphere").data.mesh;
        return JSON.stringify(meshes.find((mesh) => mesh.id === id).mesh.positions);
      };
      const round = await mesh();
      await mouse("mouseMoved", x, y, false);
      await mouse("mousePressed", x, y);
      for (let step = 1; step <= 12; step += 1) {
        await mouse("mouseMoved", x + step * 4, y + step * 2);
        await sleep(16);
      }
      const refusal = (tool, input) => direct(tool, input).then(() => null, (error) => String(error.message ?? error));
      const during = await refusal("add", { kind: "cube", name: "Too early" });
      const undoDuring = await refusal("undo");
      await mouse("mouseReleased", x + 48, y + 24, false);
      const sculpted = await waitFor(async () => (await mesh()) !== round, 5000);
      await screenshot("sculpted");
      check("an agent's edit waits for the stroke in progress",
        /The user is sculpting/.test(during ?? "") && sculpted && !(await names()).includes("Too early"), during);
      check("an agent's undo waits for the stroke in progress",
        /The user is sculpting/.test(undoDuring ?? "") && sculpted, undoDuring);
      const undone = await direct("undo");
      check("undo reports the sculpt stroke it takes back", undone.changed === true && (await mesh()) === round, undone);
      const nothing = await direct("get_selection");
      await direct("new_scene", {});
      const fresh = await mesh();
      await mouse("mousePressed", x, y);
      for (let step = 1; step <= 12; step += 1) await mouse("mouseMoved", x + step * 4, y + step * 2);
      await mouse("mouseReleased", x + 48, y + 24, false);
      await sleep(500);
      check("a new scene ends Sculpt mode", (await mesh()) === fresh, { before: nothing?.mode });
      await screenshot("sculpt-ended");
    });

    // 11. Two tabs share the stored session.
    await step(11, "tabs", async () => {
      const has = (session, name) => session?.objects?.some((object) => object.name === name);
      const storedWith = (name) => waitFor(async () => {
        const now = await stored();
        return has(now.scene, name) && now;
      });
      await direct("add", { kind: "cube", name: "In both tabs" });
      await storedWith("In both tabs");
      const tab = await (await fetch(`http://127.0.0.1:${port}/json/new?${encodeURIComponent(url)}`, { method: "PUT" })).json();
      const link = new WebSocket(tab.webSocketDebuggerUrl);
      await new Promise((open, fail) => { link.onopen = open; link.onerror = fail; });
      const inTab = (expression) => new Promise((done) => {
        link.onmessage = ({ data }) => done(JSON.parse(data).result?.result?.value);
        link.send(JSON.stringify({ id: 1, method: "Runtime.evaluate", params: { expression, awaitPromise: true, returnByValue: true } }));
      });
      await waitFor(() => inTab("typeof window.supersolid?.callTool === 'function'"), 60_000);
      await inTab(`window.supersolid.callTool("add", { kind: "sphere", name: "Only in the other tab" }).then(() => true)`);
      const theirs = await storedWith("Only in the other tab");
      check("a second tab restores the session and stores its own", has(theirs?.scene, "In both tabs"));

      await direct("set_view", { view: "top" });
      await sleep(3000);
      const turned = await stored();
      check("turning the view leaves the newer session of another tab alone",
        !!theirs && turned.scene.saved === theirs.scene.saved, { keys: Object.keys(turned) });
      await direct("add", { kind: "cube", name: "Only in this tab" });
      const replaced = await storedWith("Only in this tab");
      const apart = Object.entries(replaced ?? {}).find(([key]) => key.startsWith("tab-"));
      check("an edit keeps the other tab's work apart", has(apart?.[1], "Only in the other tab"), { keys: Object.keys(replaced ?? {}) });

      await fetch(`http://127.0.0.1:${port}/json/close/${tab.id}`);
      await reload();
      const files = await written();
      await sleep(1000);
      await screenshot("other-tab");
      await key("Tab", "Tab", 9);
      await key("Enter", "Enter", 13);
      const copied = await waitFor(async () => (await written()) > files && download("(other tab).supersolid"));
      check("the work of a closed tab is offered as a file",
        !!copied && readFileSync(join(downloads, copied), "utf8").includes("Only in the other tab"), copied);
    });
  }

  // The checks above read the app's state, which can be right behind an empty
  // window, so look at the pictures too.
  if (report.blank && process.platform === "linux" && !flag("--headed")) {
    console.error("SKIP screenshots show the Studio (headless Chrome on Linux leaves the WebGPU canvas blank; use --headed)");
  } else {
    check("screenshots show the Studio", !report.blank, report.blank);
  }

  const expected = [
    // The agent scenario provokes these on purpose.
    /WebMCP tool execution failed/,
    /Missing object/,
    /sparkle/,
  ];
  const errors = consoleLines.filter((line) =>
    (line.level === "error" || line.level === "exception") &&
    !expected.some((pattern) => pattern.test(line.text)));
  report.errors = errors;
  report.warnings = consoleLines.filter((line) => line.level === "warning" || line.level === "warn");
  check("no unexpected console errors", errors.length === 0, errors.slice(0, 5));
} catch (error) {
  if (!error.done) {
    report.steps.push({ step: "script", ok: false, detail: String(error.stack ?? error) });
    console.error(error);
  }
}
const reportPath = join(out, `${label}-report.json`);
writeFileSync(reportPath, JSON.stringify(report, null, 2));
console.log(JSON.stringify(report, null, 2));
await cleanup();
const ok = report.steps.length > 0 && report.steps.every((step) => step.ok);
console.error(`${ok ? "All checks passed" : "Some checks FAILED"}; report: ${reportPath}`);
process.exit(ok ? 0 : 1);
