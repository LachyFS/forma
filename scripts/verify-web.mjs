#!/usr/bin/env node
// Load web/dist in a real Chrome and check that Meshmallow starts: no console
// errors, GPUI's canvas up, the bracket regenerated in WebAssembly, and (with
// --harness) every WebMCP tool answering. Saves screenshots.
//
// No npm dependencies: it serves web/dist itself and drives Chrome over the
// DevTools protocol with Node's built-in WebSocket (Node 22 or later).
//
//   node scripts/verify-web.mjs [--harness] [--native-webmcp] [--headed]
//                               [--out DIR] [--chrome PATH] [--label NAME]
//                               [--webgl | --no-gpu]
//
// --webgl hides WebGPU so GPUI falls back to WebGL2; --no-gpu hides both and
// expects the page's "WebGPU is not available" error instead of the app.
//
// --native-webmcp starts Chrome with --enable-features=WebMCP and skips the
// shim, so the tools register with the browser's own document.modelContext.
import { spawn } from "node:child_process";
import { createReadStream, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { extname, join, normalize, resolve } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

const args = process.argv.slice(2);
const flag = (name) => args.includes(name);
const option = (name, fallback) => {
  const index = args.indexOf(name);
  return index >= 0 ? args[index + 1] : fallback;
};

const root = resolve(new URL("..", import.meta.url).pathname);
const dist = join(root, "web", "dist");
const out = resolve(option("--out", join(tmpdir(), "meshmallow-web")));
const chrome = option("--chrome", process.env.CHROME ??
  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome");
const harness = flag("--harness") || flag("--native-webmcp");
const nativeWebMcp = flag("--native-webmcp");
const label = option("--label", nativeWebMcp ? "native-webmcp" : harness ? "harness" : "app");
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
const query = harness ? "?webmcp=harness" : "";
const url = `http://127.0.0.1:${server.address().port}/${query}`;

const profile = mkdtempSync(join(tmpdir(), "meshmallow-chrome-"));
const features = nativeWebMcp ? ["WebMCP"] : [];
const chromeArgs = [
  `--user-data-dir=${profile}`,
  "--remote-debugging-port=0",
  "--no-first-run",
  "--no-default-browser-check",
  "--window-size=1440,900",
  "--hide-scrollbars",
  "--enable-unsafe-webgpu",
  "--enable-gpu",
  "--ignore-gpu-blocklist",
  ...(process.platform === "darwin" ? ["--use-angle=metal"] : []),
  ...(features.length ? [`--enable-features=${features.join(",")}`] : []),
  ...(flag("--headed") ? [] : ["--headless=new"]),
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

try {
  // Chrome writes the port it picked to DevToolsActivePort.
  let port;
  for (let attempt = 0; attempt < 100 && !port; attempt += 1) {
    const file = join(profile, "DevToolsActivePort");
    if (existsSync(file)) port = readFileSync(file, "utf8").split("\n")[0];
    else await sleep(100);
  }
  if (!port) throw new Error(`Chrome did not start:\n${browserLog}`);
  const targets = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
  const page = targets.find((target) => target.type === "page");
  const version = await (await fetch(`http://127.0.0.1:${port}/json/version`)).json();

  const socket = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((open, fail) => { socket.onopen = open; socket.onerror = fail; });
  let nextId = 0;
  const pending = new Map();
  const consoleLines = [];
  const webmcpEvents = [];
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
    } else if (message.method?.startsWith("WebMCP.")) {
      webmcpEvents.push(message);
    }
  };
  const send = (method, params = {}) => new Promise((done, fail) => {
    const id = ++nextId;
    pending.set(id, { done, fail });
    socket.send(JSON.stringify({ id, method, params }));
  });
  const evaluate = async (expression, awaitPromise = false) => {
    const { result, exceptionDetails } = await send("Runtime.evaluate", { expression, awaitPromise, returnByValue: true });
    if (exceptionDetails) throw new Error(exceptionDetails.exception?.description ?? exceptionDetails.text);
    return result.value;
  };
  const screenshot = async (name) => {
    const { data } = await send("Page.captureScreenshot", { format: "png" });
    const path = join(out, `${label}-${name}.png`);
    writeFileSync(path, Buffer.from(data, "base64"));
    return path;
  };

  await send("Runtime.enable");
  await send("Log.enable");
  await send("Page.enable");
  await send("Emulation.setDeviceMetricsOverride", { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
  if (flag("--webgl") || flag("--no-gpu")) {
    // Hide WebGPU so GPUI takes its WebGL2 fallback, and with --no-gpu
    // WebGL2 as well, to check the page explains why it cannot start.
    const hideWebGl2 = `const getContext = HTMLCanvasElement.prototype.getContext;
      HTMLCanvasElement.prototype.getContext = function (type, ...rest) {
        return type === "webgl2" ? null : getContext.call(this, type, ...rest);
      };`;
    await send("Page.addScriptToEvaluateOnNewDocument", {
      source: `delete Navigator.prototype.gpu; ${flag("--no-gpu") ? hideWebGl2 : ""}`,
    });
  }
  const started = Date.now();
  await send("Page.navigate", { url });

  let state;
  for (let waited = 0; waited < 90_000; waited += 250) {
    state = await evaluate("document.documentElement.dataset.meshmallow ?? null");
    if (state) break;
    await sleep(250);
  }
  const bootMs = Date.now() - started;
  const gpu = await evaluate(`(async () => {
    // GPUI's canvas answers getContext("webgpu") only if it runs on WebGPU.
    const canvas = document.querySelector("body > canvas");
    const canvasApi = canvas ? (canvas.getContext("webgpu") ? "webgpu" : "webgl2") : null;
    if (!navigator.gpu) return { canvasApi, webgpu: false };
    const adapter = await navigator.gpu.requestAdapter();
    if (!adapter) return { canvasApi, webgpu: true, adapter: null };
    const info = adapter.info ?? {};
    return { canvasApi, webgpu: true, vendor: info.vendor, architecture: info.architecture };
  })()`, true);

  let harnessResult = null;
  if (harness && state === "running") {
    harnessResult = await evaluate(`(async () => {
      for (let i = 0; i < 400 && !globalThis.meshmallowHarness; i++) await new Promise(r => setTimeout(r, 50));
      if (!globalThis.meshmallowHarness) return { passed: false, results: [], native: null };
      const passed = await globalThis.meshmallowHarness.done;
      return { passed, results: globalThis.meshmallowHarness.results.map(({ step, ok }) => ({ step, ok })),
               native: !globalThis.meshmallowWebMcpShim, registration: globalThis.meshmallowWebMcp };
    })()`, true);
  } else if (state === "running") {
    // Give the in-browser CAD regeneration time to land.
    await sleep(4000);
  }
  // An agent's view: Chrome's DevTools WebMCP domain lists the page's tools
  // and invokes one, as chrome-devtools-mcp does.
  let agent = null;
  if (nativeWebMcp && state === "running") {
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
      const tools = webmcpEvents
        .filter((event) => event.method === "WebMCP.toolsAdded")
        .flatMap((event) => event.params.tools);
      const tool = tools.find((candidate) => candidate.name === "get_scene_info");
      const { invocationId } = await send("WebMCP.invokeTool", {
        frameId: tool.frameId,
        ...(tool.toolId ? { toolId: tool.toolId } : { toolName: tool.name }),
        input: { include_objects: false },
      });
      const response = await waitFor(() => webmcpEvents.find((event) =>
        event.method === "WebMCP.toolResponded" && event.params.invocationId === invocationId));
      const output = response?.params.output;
      const result = typeof output === "string" ? JSON.parse(output) : output;
      agent = {
        tools: tools.map(({ name, annotations }) => ({ name, readOnly: annotations?.readOnly ?? false })),
        status: response?.params.status ?? "no response",
        counts: result?.counts,
        parts: result?.parts,
      };
    } catch (error) {
      agent = { error: String(error.message ?? error) };
    }
  }
  const shots = [await screenshot("loaded")];

  if (state === "running") {
    // Orbit: drag across the viewport, then zoom with the wheel.
    const at = { x: 900, y: 450 };
    await send("Input.dispatchMouseEvent", { type: "mouseMoved", ...at });
    await send("Input.dispatchMouseEvent", { type: "mousePressed", ...at, button: "left", buttons: 1, clickCount: 1 });
    for (let step = 1; step <= 12; step += 1) {
      await send("Input.dispatchMouseEvent", { type: "mouseMoved", x: at.x - step * 18, y: at.y - step * 4, button: "left", buttons: 1 });
      await sleep(16);
    }
    await send("Input.dispatchMouseEvent", { type: "mouseReleased", x: at.x - 216, y: at.y - 48, button: "left", buttons: 0, clickCount: 1 });
    await send("Input.dispatchMouseEvent", { type: "mouseWheel", ...at, deltaX: 0, deltaY: -240 });
    await sleep(800);
    shots.push(await screenshot("orbited"));
  }

  const status = await evaluate("document.documentElement.dataset.meshmallow ?? null");
  // The harness calls ping with bad input on purpose, and Chrome logs the
  // rejection its tool returns.
  const expected = harness ? [/WebMCP tool execution failed: .*message must be a string/] : [];
  const errors = consoleLines.filter((line) =>
    (line.level === "error" || line.level === "exception") &&
    !expected.some((pattern) => pattern.test(line.text)));
  const warnings = consoleLines.filter((line) => line.level === "warning" || line.level === "warn");
  const report = {
    url,
    chrome: version.Browser,
    state: status,
    bootMs,
    gpu,
    harness: harnessResult,
    agent,
    errors,
    warnings,
    screenshots: shots,
  };
  console.log(JSON.stringify(report, null, 2));
  const ok = flag("--no-gpu")
    ? status === "failed"
    : status === "running" && errors.length === 0 && (!harness || harnessResult?.passed) &&
      (!nativeWebMcp || (harnessResult?.native && agent?.status === "Completed"));
  await cleanup();
  process.exit(ok ? 0 : 1);
} catch (error) {
  console.error(error);
  await cleanup();
  process.exit(1);
}
