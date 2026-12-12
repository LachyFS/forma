# Meshmallow in the browser

`crates/meshmallow-web` builds the real Meshmallow Studio for
`wasm32-unknown-unknown`. The window, panels, inspector, command palette and
viewport are the same code as the desktop app (`meshmallow::run_studio_with`
in `meshmallow-app`), drawn by GPUI 0.3's web platform. The viewport is
rendered by `meshmallow-render` on WebGPU in all three shading modes
(Solid, Material Preview and Rendered). The truck B-rep kernel regenerates
CAD parts in WebAssembly. The page offers 24 WebMCP tools to in-browser
agents ([WEBMCP.md](WEBMCP.md), and the `meshmallow-web` skill).

![The Studio in Chrome 158, Rendered mode](images/web-studio.png)

## Build, serve, check

Prerequisites: rustup with the 1.100.0 toolchain (the script adds the wasm
target), Python 3 for the server, and Node 22 or later plus Google Chrome
for the browser check. The wasm-bindgen CLI is installed under the cargo
target directory on first use, at the exact version in `Cargo.lock`.
`wasm-opt` is optional; the script finds it on `PATH` or in the wasm-pack
cache, or set `WASM_OPT` (`WASM_OPT=0` skips it, which builds faster).

```sh
scripts/build-web.sh                 # release wasm into web/dist/
scripts/serve-web.sh                 # http://127.0.0.1:8080/
node scripts/verify-web.mjs --out artifacts/web --size 1512x884 --scale 2
node scripts/verify-web.mjs --native-webmcp    # Chrome's own WebMCP and the DevTools domain
node scripts/verify-web.mjs --quick            # startup and the three shading modes only
node scripts/verify-web.mjs --webgl            # hide WebGPU: the UI runs, the viewport cannot
node scripts/verify-web.mjs --no-gpu           # expect the "not available" page
scripts/test-wasm.sh                 # portable core and CAD tests under Node
```

`web/dist/` holds `index.html`, the wasm-bindgen glue `meshmallow_web.js`,
`meshmallow_web_bg.wasm`, and the WebMCP shim and harness. It is static: any
server works if it sends `application/wasm` for `.wasm` and serves over
HTTPS or `localhost` (WebGPU and WebMCP need a secure context). The build is
single-threaded, so it needs no SharedArrayBuffer and no COOP/COEP headers.

`?webmcp=shim` installs a stand-in `document.modelContext` in browsers
without WebMCP; `?webmcp=harness` also runs `web/webmcp-harness.js`, which
calls the tools the way an agent would and shows the results in a panel.

`verify-web.mjs` has no npm dependencies. It serves `web/dist` itself,
starts Chrome (headless unless `--headed`) with `--enable-unsafe-webgpu`
and `--use-angle=metal` on macOS, and drives it over the DevTools protocol.
It checks, with a screenshot at each step and a JSON report:

1. startup: the Studio up, the bracket regenerated, the first viewport frame;
2. Material Preview, Solid and Rendered;
3. frame times while orbiting, and the Rendered sample rate;
4. an agent session through WebMCP: add a sphere, apply the gold preset,
   undo and redo, a failing batch that changes nothing, an unknown field
   rejected, Rendered shading and `render_viewport_png`, the agent log;
5. a reload that restores the autosave;
6. files through the Studio's own commands: Save, Open, Import OBJ, Export
   OBJ, STL and STEP, and the STL and STEP imported back.

It fails on any unexpected console error. `--scale 2` passes
`--force-device-scale-factor=2` so screenshots match a Retina capture of the
desktop app (`meshmallow --ui-capture DIR workspace solid-mode
rendered-object-tab`, 1512x884 logical).

## Toolchain

The workspace pins Rust 1.100.0 in `rust-toolchain.toml`, and the web
scripts also pass `+1.100.0` explicitly (override with
`MESHMALLOW_WEB_TOOLCHAIN`). Every GPUI and browser dependency of
`meshmallow-web` is declared for the wasm target only, so `cargo test` and
`cargo clippy` build the crate natively and test its tool table. Check the
browser build with
`cargo clippy --target wasm32-unknown-unknown -p meshmallow-web`.

The wasm-bindgen CLI and the `wasm-bindgen` crate must be the same version
exactly; the scripts read it from `Cargo.lock` rather than trusting a global
install.

## Size

Release build, Rust 1.100.0, `lto = "thin"`, `codegen-units = 1`, with the
modelling tools (modifier stack, edit tools, UV editor) included:

| Stage | Raw | gzip -9 | brotli -q 11 |
| --- | --- | --- | --- |
| `cargo build` output | 25.56 MiB | | |
| after wasm-bindgen and `wasm-opt -O2` (shipped) | 18.43 MiB | 6.76 MiB | 4.46 MiB |
| `meshmallow_web.js` glue | 166 KiB | 24 KiB | |

The bulk is GPUI with wgpu and naga, the Studio itself, meshmallow-render
with its WGSL, the truck kernel, and the embedded fonts and icons. Serving
brotli is the cheapest lever; an `opt-level = "s"` profile for the web
build is the next.

## Startup and frame times

Chrome 158 headless on an Apple Silicon Mac, WebGPU on Metal, 1512x884 at
2x (the viewport is 2362x1600 device pixels). The GPU and CPUs were shared
with other builds and renders while these were taken, so the numbers move
a lot between runs; both ends of what was seen are given.

| Measurement | Browser | Desktop app, same scene and size |
| --- | --- | --- |
| Page load to Studio shown | 2.4 to 2.8 s (5.1 s under heavy load) | |
| Page load to first viewport frame | 2.9 to 3.6 s (6.1 s under heavy load) | |
| Reload to restored autosave drawn | 3.1 to 3.6 s | |
| Solid orbit, per frame | 78 to 81 ms quiet; 210 to 360 ms under load | 40 ms median quiet; about 200 ms under load (`navigation-bench`) |
| Material Preview orbit, per frame | 225 to 370 ms (only measured under load) | 46 to 55 ms |
| Rendered, per sample (1208x818) | 4.7 to 17 ms quiet; 65 to 160 ms under load | 38 ms per orbit frame |
| Rendered, to 128 samples | 0.9 to 2.4 s quiet; 8.7 to 10.9 s under load | |

The page itself stays responsive while orbiting: page frames are 16.7 ms
at the median, and the main thread was about 93% idle in a profile. The
cost is in the GPU work and its readback (see below). The status bar's
timer shows the last viewport frame time, as on the desktop.

`globalThis.meshmallowRenderStats` holds the last 240 viewport frames (total
and GPU-plus-readback milliseconds, mode, samples, size) for anyone who
wants to measure further.

## How it is put together

| File | Role |
| --- | --- |
| `crates/meshmallow-web/src/lib.rs` | The `#[wasm_bindgen] start()` export: `gpui_platform::web_init()`, then `single_threaded_web().with_assets(meshmallow::Assets).run(...)` opening the Studio with `run_studio_with`, then the WebMCP host. |
| `crates/meshmallow-web/src/tools.rs` | The WebMCP tool table and dispatcher: JSON in, JSON out, no browser code, tested natively. |
| `crates/meshmallow-web/src/host.rs` | Runs the tools against the live Studio (`StudioHandle`), waits for the GPU for `render_viewport_png`, records every call in the agent log. |
| `crates/meshmallow-web/src/webmcp.rs` | The browser bridge: `registerTool` with an `AbortSignal`, `window.meshmallow.callTool`, the agent-call events. |
| `crates/meshmallow-app/src/platform/` | What differs per platform, behind one interface: `native.rs` and `web.rs` (file pickers, saving, preferences, autosave storage), and `render_worker_web.rs` (the viewport renderer as an async task). |
| `crates/meshmallow-app/src/app/web.rs` | Restores the autosave on startup and keeps it current. |
| `web/index.html` | Loading state, the canvas host, and errors for missing WebGPU, GPUI's own graphics failure, and a trapped module. |

The desktop build is unchanged: the web code is behind
`cfg(target_family = "wasm")`, and the native paths compile as before.

### The viewport

On the desktop, the viewport renderer runs on its own thread and blocks on
the GPU. A page cannot block and this build has no threads, so in the
browser the same renderer (`meshmallow_render::Renderer`, created with
`with_backend_async`) runs as an async task on the page's event loop. Each
frame is rendered with WebGPU compute shaders, read back with `mapAsync`,
swizzled to BGRA and handed to GPUI as a `RenderImage`, so the UI composites
it exactly as on the desktop. It is the same wgpu renderer the desktop uses
by default, with the browser's WebGPU as its backend; Rendered accumulates
samples progressively.

Nearly all of a viewport frame's time is spent waiting for the GPU work and
its readback; the page's main thread is mostly idle. A bare readback of a
full 2362x1600 frame measured about 5 ms, so most of the time is the
compute passes themselves, which run several times slower under Chrome's
WebGPU than natively here. Turning off Dawn's robustness checks
(`--enable-dawn-features=disable_robustness`) made no difference; the cause is not known
yet. GPUI 0.3 takes images as CPU pixels (`RenderImage`), so skipping the
readback would need a texture-sharing API in GPUI.

### Files

| Command | In the browser |
| --- | --- |
| Open (⌘O) | The File System Access picker where the browser has it (Chrome, Edge), otherwise a file input. The file is read into memory. |
| Save (⌘S), Save As (⇧⌘S) | The File System Access save picker, remembered per file so a later Save writes back to it; otherwise a download. |
| Import OBJ, STL, STEP | A picker, then the byte importers of `meshmallow-core` and `meshmallow-cad`. STL asks for units first, as on the desktop. |
| Export OBJ, STL, STEP | A save picker or a download. |
| Autosave | The scene is written to IndexedDB about a second after the last change (edits, undo, camera moves, agent calls) and restored on reload, with the status "Restored your last session from this browser". Selection, shading mode and undo history are not kept. |
| Preferences | `localStorage`. |

Pages and tests can set `globalThis.meshmallowFiles.download = true` to
skip the File System Access pickers and always use the file input and
downloads; `globalThis.meshmallowFiles.written` lists what was written.

## CAD in the browser

truck 0.6 builds and runs on `wasm32-unknown-unknown` unpatched; its random
numbers come through `getrandom` 0.2 with the `js` feature and its clock
through `chrono` with `js-sys`. In our crates:

- `meshmallow-core`: file and atomic-write I/O is compiled out in the
  browser, with byte-based equivalents for every format
  (`Scene::to_bytes`/`from_bytes`, `import_obj_bytes`, `import_stl_bytes`,
  `export_obj_bytes`, `export_stl_bytes`).
- `meshmallow-cad`: the process host (`CadHost`, its thread and sink),
  `worker::serve_stdio` and the worker binary are compiled out, and
  `std::time::Instant` (which panics in the browser) becomes `web_time`.

`meshmallow_cad::InProcessHost` runs the same request and response protocol
as the worker process, in the calling thread, through the same handler the
worker uses. `default_backend(sink)` picks the process host natively and
the in-process host in the browser. In the browser each queued job runs in
its own `setTimeout(0)` task, so the page paints and handles input between
jobs, and queued regenerations of one part are coalesced into the newest.

Limits, because nothing isolates the kernel:

- A panic is fatal. `wasm32-unknown-unknown` aborts on panic, so a kernel
  panic traps the whole module; the page shows "Meshmallow stopped" and a
  reload is the only recovery (the autosave brings the last scene back).
- A hang freezes the tab. Nothing can interrupt code running on the main
  thread, so the per-feature timeout and skip-and-retry of the process host
  do not exist here.
- A job blocks input for its duration. Chunking is per job, not per feature.

The way to get isolation back is a dedicated Web Worker running the same
handler, posting jobs as the existing JSON protocol, with a timer per
feature and `worker.terminate()` on timeout. It needs a second wasm entry
point and a `CadBackend` that wraps the Worker.

## Compared with the desktop app

The desktop half of the comparison comes from
`cargo build -p meshmallow --features offscreen-capture` and
`meshmallow --ui-capture DIR workspace solid-mode rendered-object-tab`,
which renders the window offscreen (it works with the screen locked). The
browser half is `verify-web.mjs --size 1512x884 --scale 2`; join them with
`ffmpeg -i desktop.png -i web.png -filter_complex hstack both.png`.

Side by side at 1512x884, the layout, theme, title bar modes, tool rail,
outliner, inspector, viewport overlays, gizmo, CAD timeline and status bar
match, as do the shaded viewport images in all three modes. What still
differs:

- No window chrome: there are no macOS traffic lights or rounded corners,
  and the project title sits at the left edge of the title bar.
- Text is rasterized by GPUI's web text system (cosmic-text) instead of
  CoreText, so it is slightly lighter, most visibly in semibold labels and
  buttons.
- Monospace text (the shader code editor) uses a fallback face.
- Rendered mode shows the raw path-traced image: Open Image Denoise is not
  available in the browser.
- Viewport frames are slower (see the table above), so orbiting is visibly
  less smooth than on the desktop.

## Known gaps

- Only Chrome 158 on macOS (WebGPU on Metal) has been checked. Safari,
  Firefox, Windows, Linux and mobile browsers are untested.
- WebGPU is required for the viewport. Under WebGL2 the UI runs but the
  viewport reports that it cannot render.
- File System Access pickers were not exercised by the automated check
  (they need a person); the file input and download paths were.
- Saving through a picker or download finishes asynchronously; a failure is
  logged to the console rather than shown in the status bar.
- Rendered-image export (PNG) and the Blender reference render are not
  available or not tested in the browser.
- The CAD kernel runs on the main thread without isolation (above).
- One autosave per origin: with two tabs open, the last one to change wins.
