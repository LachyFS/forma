// A small stand-in for the WebMCP `document.modelContext` API, for testing
// Supersolid's tools in browsers that do not ship WebMCP yet. It follows the
// W3C Web Machine Learning CG draft as of December 2026 (see
// docs/WEBMCP.md), covering what a page and a test need:
//
//   registerTool(tool, { signal })     Promise<undefined>, abort to remove
//   getTools()                         Promise<Tool[]>
//   executeTool(tool, input, { signal }) Promise<string> (JSON)
//   waitForToolsUntil(promise)         accepted, no effect here
//   toolchange, toolactivated, toolcancel events
//
// It installs nothing when the browser already has `document.modelContext`,
// so the same page exercises the native API where it exists. For a fuller
// polyfill use @w3c/webmcp-polyfill; this file has no dependencies so it
// can ship in web/dist as is.

const NAME = /^[A-Za-z0-9_.-]{1,128}$/;

class ToolEvent extends Event {
  constructor(type, toolName) {
    super(type);
    this.toolName = toolName;
  }
}

class ModelContextShim extends EventTarget {
  #tools = new Map();
  #handlers = {};

  registerTool(tool, options = {}) {
    try {
      if (!tool || typeof tool !== "object") throw new TypeError("registerTool needs a tool object");
      if (typeof tool.execute !== "function") throw new TypeError("tool.execute must be a function");
      if (!NAME.test(String(tool.name))) {
        throw new DOMException(`Invalid tool name ${JSON.stringify(tool.name)}`, "InvalidStateError");
      }
      if (!tool.description) throw new DOMException("A tool needs a description", "InvalidStateError");
      if (this.#tools.has(tool.name)) {
        throw new DOMException(`A tool named ${tool.name} is already registered`, "InvalidStateError");
      }
      for (const key of ["inputSchema", "outputSchema"]) {
        if (tool[key] !== undefined) JSON.stringify(tool[key]);
      }
    } catch (error) {
      return Promise.reject(error);
    }
    const signal = options.signal;
    if (signal?.aborted) return Promise.resolve(undefined);
    const entry = {
      name: tool.name,
      title: tool.title ?? "",
      description: tool.description,
      inputSchema: tool.inputSchema ?? null,
      outputSchema: tool.outputSchema ?? null,
      annotations: tool.annotations ?? null,
      execute: tool.execute,
    };
    this.#tools.set(tool.name, entry);
    signal?.addEventListener("abort", () => {
      if (this.#tools.get(tool.name) === entry) {
        this.#tools.delete(tool.name);
        this.#changed();
      }
    }, { once: true });
    this.#changed();
    return Promise.resolve(undefined);
  }

  waitForToolsUntil(promise) {
    Promise.resolve(promise).catch(() => {});
  }

  async getTools() {
    return [...this.#tools.values()].map((entry) => Object.freeze({
      name: entry.name,
      title: entry.title,
      description: entry.description,
      inputSchema: entry.inputSchema,
      outputSchema: entry.outputSchema,
      annotations: entry.annotations,
      origin: location.origin,
      source: window,
    }));
  }

  async executeTool(tool, input = {}, options = {}) {
    const entry = this.#tools.get(tool?.name);
    if (!entry) throw new DOMException(`No tool named ${tool?.name}`, "InvalidStateError");
    const controller = new AbortController();
    options.signal?.addEventListener("abort", () => controller.abort(options.signal.reason), { once: true });
    this.dispatchEvent(new ToolEvent("toolactivated", entry.name));
    const abandoned = new Promise((_, reject) => {
      controller.signal.addEventListener("abort", () => {
        this.dispatchEvent(new ToolEvent("toolcancel", entry.name));
        reject(new DOMException("The tool call was cancelled", "AbortError"));
      }, { once: true });
    });
    const result = await Promise.race([
      entry.execute(input ?? {}, { signal: controller.signal }),
      abandoned,
    ]);
    const json = JSON.stringify(result);
    if (json === undefined) throw new DOMException("The tool result is not JSON", "OperationError");
    return json;
  }

  #changed() {
    queueMicrotask(() => this.dispatchEvent(new Event("toolchange")));
  }

  #handler(type) {
    return this.#handlers[type] ?? null;
  }

  #setHandler(type, handler) {
    if (this.#handlers[type]) this.removeEventListener(type, this.#handlers[type]);
    this.#handlers[type] = typeof handler === "function" ? handler : null;
    if (this.#handlers[type]) this.addEventListener(type, this.#handlers[type]);
  }

  get ontoolchange() { return this.#handler("toolchange"); }
  set ontoolchange(handler) { this.#setHandler("toolchange", handler); }
  get ontoolactivated() { return this.#handler("toolactivated"); }
  set ontoolactivated(handler) { this.#setHandler("toolactivated", handler); }
  get ontoolcancel() { return this.#handler("toolcancel"); }
  set ontoolcancel(handler) { this.#setHandler("toolcancel", handler); }
}

export const native = "modelContext" in document;

if (!native) {
  const context = new ModelContextShim();
  Object.defineProperty(Document.prototype, "modelContext", {
    configurable: true,
    enumerable: true,
    get() { return context; },
  });
  globalThis.supersolidWebMcpShim = true;
  console.info("WebMCP: no native document.modelContext, installed the Supersolid test shim");
} else {
  console.info("WebMCP: using the browser's native document.modelContext");
}
