# Meshmallow in the browser

`crates/meshmallow-web` builds Meshmallow for `wasm32-unknown-unknown`. Today
it is a proof that the whole stack runs in a browser: GPUI 0.3 draws the UI
with WebGPU (or WebGL2), `meshmallow-core` builds the studio scene, the truck
B-rep kernel regenerates the bracket part in WebAssembly, and the page offers
WebMCP tools to in-browser agents. The real Studio replaces the proof window
once `meshmallow-app` is on GPUI 0.3 (see [Mounting the Studio](#mounting-the-studio)).

![The web proof in Chrome 158](images/web-proof.png)

## Build, serve, check

Prerequisites: rustup with the 1.100.0 toolchain (the script adds the wasm
target), Python 3 for the server, and Node 22 or later plus Google Chrome
for the browser check. The wasm-bindgen CLI is installed into `target/` on
first use, at the exact version in `Cargo.lock`. `wasm-opt` is optional; the
script finds it on `PATH` or in the wasm-pack cache, or set `WASM_OPT`.

```sh
scripts/build-web.sh                 # release wasm into web/dist/
scripts/serve-web.sh                 # http://127.0.0.1:8080/
node scripts/verify-web.mjs          # load it in headless Chrome, save screenshots
node scripts/verify-web.mjs --harness          # also call the WebMCP tools (shim)
node scripts/verify-web.mjs --native-webmcp    # Chrome's own WebMCP
node scripts/verify-web.mjs --webgl            # force the WebGL2 fallback
node scripts/verify-web.mjs --no-gpu           # expect the "not available" page
scripts/test-wasm.sh                 # portable core and CAD tests under Node
```

`web/dist/` holds `index.html`, the wasm-bindgen glue `meshmallow_web.js`,
`meshmallow_web_bg.wasm`, and the WebMCP shim and harness. It is static: any
server works if it sends `application/wasm` for `.wasm` (for streaming
compilation) and serves over HTTPS or `localhost` (WebGPU and WebMCP need a
secure context). The build is single-threaded, so it needs no
SharedArrayBuffer and no COOP/COEP headers.

`verify-web.mjs` has no npm dependencies: it serves `web/dist` itself,
starts Chrome with `--enable-unsafe-webgpu` (and `--use-angle=metal` on
macOS), drives it over the DevTools protocol with Node's built-in WebSocket,
fails on any console error, drags and scrolls the viewport, and writes
screenshots (`--out DIR`, default a temporary directory). Headless Chrome on
macOS gets a real Metal WebGPU adapter this way.

## Toolchain

GPUI 0.3 is built here with Rust 1.100.0 (`cargo +1.100.0`), while
`rust-toolchain.toml` pins 1.92 for the workspace. Moving the workspace pin
belongs to the GPUI 0.3 upgrade of `meshmallow-app`; until then the web
scripts pass `+1.100.0` explicitly (override with
`MESHMALLOW_WEB_TOOLCHAIN`). Every GPUI and browser dependency of
`meshmallow-web` is declared for the wasm target only, so `cargo test` and
`cargo clippy` on the pinned toolchain still build the crate natively and
test its portable modules.

The wasm-bindgen CLI and the `wasm-bindgen` crate must be the same version
exactly; the scripts read it from `Cargo.lock` (0.2.128 today) rather than
trusting a global install.

## Size

Release build, Rust 1.100.0, `lto = "thin"`, `codegen-units = 1`:

| Stage | Raw | gzip -9 | brotli -q 11 |
| --- | --- | --- | --- |
| `cargo build` output | 16.95 MiB | | |
| after wasm-bindgen | 14.88 MiB | 4.71 MiB | |
| after `wasm-opt -O2` (shipped) | 11.65 MiB | 4.32 MiB | 2.95 MiB |
| `wasm-opt -Oz` instead | 11.34 MiB | 4.32 MiB | |
| `meshmallow_web.js` glue | 158 KiB | 23 KiB | |

`-Oz` saves 3% raw and nothing compressed, so the script uses `-O2` (set
`WASM_OPT_LEVEL` to change it). The bulk is GPUI with wgpu and naga, the
truck kernel, and 0.8 MiB of embedded Inter fonts. Levers if size matters
before features do: an `opt-level = "s"` profile for the web build, one font
weight, and serving brotli.

## How the crate is put together

| File | Role |
| --- | --- |
| `src/lib.rs` | The `#[wasm_bindgen] start()` export. Calls `gpui_platform::web_init()` (panic hook and logging), then `gpui_platform::single_threaded_web().run(...)` and `app::mount(cx)`. |
| `src/app.rs` | The proof window: header, scene outline, viewport, status bar. Owns the scene, the CAD backend and the WebMCP registration. |
| `src/fonts.rs` | Registers Inter Regular and SemiBold. GPUI cannot read the browser's fonts, so text needs embedded faces. |
| `src/preview.rs` | A CPU projection of the scene into flat-shaded polygons sorted far to near, painted with GPUI paths. A stand-in until `meshmallow-render` has a WebGPU path. |
| `src/tools.rs`, `src/webmcp.rs` | WebMCP tools and their browser bridge; see [WEBMCP.md](WEBMCP.md). |
| `web/index.html` | Loading state, the canvas host, and errors for missing graphics, GPUI's own graphics failure, and a trapped module. |

GPUI's web platform creates its own `<canvas>`, appends it to `<body>` at
100% size, tries WebGPU and falls back to WebGL2, and on failure appends a
`<p>` with the reason. The page watches for both: the canvas hides the
loading state, the `<p>` becomes the styled error.

## CAD in the browser

truck 0.6 builds and runs on `wasm32-unknown-unknown` unpatched; its random
numbers come through `getrandom` 0.2 with the `js` feature and its clock
through `chrono` with `js-sys`. Nothing in truck is gated. In our crates:

- `meshmallow-core`: file and atomic-write I/O is compiled out in the
  browser, with byte-based equivalents for every format
  (`Scene::to_bytes`/`from_bytes`, `import_obj_bytes`, `import_stl_bytes`,
  `export_obj_bytes`, `export_stl_bytes`). The benchmark binaries are stubs
  there.
- `meshmallow-cad`: the process host (`CadHost`, its thread and sink),
  `worker::serve_stdio` and the worker binary are compiled out, and
  `std::time::Instant` (which panics in the browser) becomes `web_time`.

### The in-process host

`meshmallow_cad::InProcessHost` runs the same request and response protocol
as the worker process, in the calling thread, through the same handler the
worker uses. Both hosts implement `CadBackend` (`submit`, `regenerate`,
`pending`, `shutdown`), and `default_backend(sink)` picks the process host
natively and the in-process host in the browser. Native builds keep process
isolation by default, and the process host and its tests are unchanged.

In the browser the host runs on the main thread with cooperative chunking:
each queued job runs in its own `setTimeout(0)` task, so the browser paints
and handles input between jobs, and queued regenerations of one part are
coalesced into the newest. The proof submits the bracket after the first
frame is up; it regenerates in about 2.1 s in Chrome 158 on an Apple Silicon
Mac (27 B-rep faces, 20,274 triangles).

Limits, because nothing isolates the kernel:

- A panic is fatal. `wasm32-unknown-unknown` aborts on panic, so a kernel
  panic traps the whole module and takes Meshmallow down with it; the page
  shows "Meshmallow stopped" and a reload is the only recovery. The process
  host would have restarted the worker and retried without the failing
  feature.
- A hang freezes the tab. There is no watchdog: nothing can interrupt code
  running on the main thread, so the per-feature timeout and skip-and-retry
  of the process host do not exist here.
- A job cannot be interrupted, and blocks input for its duration (the
  bracket's 2 s included). Chunking is per job, not per feature.
- The debug jobs that hang, abort or send a bad frame are ignored.

### Next: a Web Worker

The way to get isolation back is a dedicated Worker running the same handler:
the host posts each job as the existing JSON protocol and receives events the
same way; the main thread keeps a timer per feature and on timeout calls
`worker.terminate()`, spawns a fresh one and retries with the feature
skipped, exactly as the process host does; and a trap kills only the worker.
The compiled `WebAssembly.Module` can be posted to the worker so it is not
compiled twice, and scene data crosses as JSON as it does over the pipe
today. It needs a second wasm entry point (or a second export of this
module) and a `CadBackend` implementation that wraps the Worker. It was left
for later because the in-process host proves the kernel and protocol in the
browser with far less machinery, and GPUI's single-threaded web platform has
no worker plumbing to reuse.

## Mounting the Studio

When `meshmallow-app` builds with GPUI 0.3 for the web:

1. Make `meshmallow` a wasm dependency of `meshmallow-web` (or move the
   `start()` export into the app crate) and replace `app::mount(cx)` in
   `src/lib.rs` with `meshmallow::run_studio(cx)`. Call
   `fonts::register(cx)` first.
2. Use `meshmallow_core::studio` for the startup scene; it is a copy of
   `crates/meshmallow-app/src/startup.rs`, which can now re-export it.
3. Hold the CAD host as `Box<dyn meshmallow_cad::CadBackend>` from
   `meshmallow_cad::default_backend`; `CadHost` does not exist in the
   browser.
4. Compile out what the browser cannot do: native file dialogs, the updater
   (`meshmallow-update` pulls in velopack), path-based save and load (use the
   byte APIs with a browser download and file picker), threads, and
   `std::time::Instant`. In `meshmallow-render`, the navigation benchmark
   binary calls `Scene::load`, which does not exist in the browser; it needs
   a stub `main` like the core benchmarks.
5. Register the WebMCP tools with a handler that reads and edits the Studio
   entity, and keep the `Registration` alive in it.
6. Replace the CPU preview with `meshmallow-render`'s WebGPU path.

## Known gaps

- The preview has no depth buffer: where objects meet the floor, a few floor
  polygons sorted in front of an object's lower edge show through.
- Only Chrome (158, WebGPU on Metal, and the WebGL2 fallback) has been
  checked. Safari, Firefox and mobile browsers are untested.
- No file import or export UI in the proof; the byte APIs are ready for it.
