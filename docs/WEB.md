# Supersolid in the browser

`crates/supersolid-web` builds the real Supersolid Studio for
`wasm32-unknown-unknown`. The window, panels, inspector, command palette and
viewport are the same code as the desktop app (`supersolid::run_studio_with`
in `supersolid-app`), drawn by GPUI 0.3's web platform. The viewport is
rendered by `supersolid-render` on WebGPU in all three shading modes
(Solid, Material Preview and Rendered), as is the Material tab's preview
ball. The truck B-rep kernel regenerates
CAD parts in WebAssembly. The page offers WebMCP tools to in-browser
agents ([WEBMCP.md](WEBMCP.md), and the `supersolid-web` skill).

![The Studio in Chrome 158, Rendered mode](images/web-studio.png)

## Build, serve, check

Prerequisites: rustup with the 1.100.0 toolchain (the script adds the wasm
target), Python 3 for the server, and Node 22 or later plus Google Chrome
for the browser check. The wasm-bindgen CLI is installed under the cargo
target directory on first use, at the exact version in `Cargo.lock`.
`wasm-opt` is optional; the script finds it on `PATH` or in the wasm-pack
cache, or set `WASM_OPT` (`WASM_OPT=0` skips it, which builds faster).

```sh
scripts/build-web.sh                 # optimized wasm into web/dist/ (PROFILE=release builds faster)
scripts/serve-web.sh                 # http://127.0.0.1:8080/
node scripts/verify-web.mjs --out artifacts/web --size 1512x884 --scale 2
node scripts/verify-web.mjs --native-webmcp    # Chrome's own WebMCP and the DevTools domain
node scripts/verify-web.mjs --quick            # startup and the three shading modes only
node scripts/verify-web.mjs --webgl            # hide WebGPU: the UI runs, the viewport cannot
node scripts/verify-web.mjs --no-gpu           # expect the "not available" page
scripts/test-wasm.sh                 # portable core and CAD tests under Node
```

`web/dist/` holds `index.html`, the wasm-bindgen glue `supersolid_web.js`,
`supersolid_web_bg.wasm`, and the WebMCP shim and harness. It is static: any
server works if it sends `application/wasm` for `.wasm` and serves over
HTTPS or `localhost` (WebGPU and WebMCP need a secure context). The build is
single-threaded, so it needs no SharedArrayBuffer and no COOP/COEP headers.

`?webmcp=shim` installs a stand-in `document.modelContext` in browsers
without WebMCP; `?webmcp=harness` also runs `web/webmcp-harness.js`, which
calls the tools the way an agent would and shows the results in a panel.

`verify-web.mjs` has no npm dependencies. It serves `web/dist` itself,
starts Chrome (headless unless `--headed`) with `--enable-unsafe-webgpu`
and `--use-angle=metal` on macOS, and drives it over the DevTools protocol.
On Linux it uses Vulkan. Headless Chrome there runs WebGPU but leaves the
canvas blank in screenshots, so the script takes the pictures from the canvas
itself. If they are blank too, it skips its check of them; use `--headed`
then. It checks, with a screenshot at each step and a JSON report:

1. startup: the Studio up, the bracket regenerated, the first viewport frame;
2. Material Preview, Solid and Rendered;
3. frame times while orbiting, and the Rendered sample rate;
4. an agent session through WebMCP: the tools registered before the
   Studio is up and an early call answered once it is, add a sphere, apply
   the gold preset, undo and redo, a failing batch that changes nothing and
   says why, an unknown field rejected, a long call cancelled through its
   `AbortSignal`, Rendered shading and `render_viewport_png`, the agent log;
5. a reload that restores the autosave;
6. files through the Studio's own commands: Save, Open, Import OBJ, Export
   OBJ, STL and STEP, the STL and STEP imported back, a failed save shown
   in the status bar, and two files of the same name through stand-ins for
   Chrome's pickers;
7. what the autosave protects: New asks before it replaces a restored
   session, an orbit stores only the view, and curves are stored while Draw
   mode is open;
8. a session that does not open is kept and offered as a download;
9. a session that cannot be read is not written over;
10. an agent and the user at once: a sculpt stroke holds off an agent's
    edit and undo, and the undo tool reports the stroke it takes back;
11. two tabs: turning the view in one leaves the newer session of the other
    alone, an edit keeps the other's work apart, and once that tab is closed
    its work is offered as a download.

`--steps 7,8` runs only those after startup.

`node --test scripts/tests/web-platform.test.mjs` covers the file and
autosave JavaScript of `platform/web.rs` without a browser.

It fails on any unexpected console error. `--scale 2` passes
`--force-device-scale-factor=2` so screenshots match a Retina capture of the
desktop app (`supersolid --ui-capture DIR workspace solid-mode
rendered-object-tab`, 1512x884 logical).

## Toolchain

The workspace pins Rust 1.100.0 in `rust-toolchain.toml`, and the web
scripts also pass `+1.100.0` explicitly (override with
`SUPERSOLID_WEB_TOOLCHAIN`). Every GPUI and browser dependency of
`supersolid-web` is declared for the wasm target only, so `cargo test` and
`cargo clippy` build the crate natively and test its tool table. Check the
browser build with
`cargo clippy --target wasm32-unknown-unknown -p supersolid-web`.

The wasm-bindgen CLI and the `wasm-bindgen` crate must be the same version
exactly; the scripts read it from `Cargo.lock` rather than trusting a global
install.

## Size

`scripts/build-web.sh` builds the `web` profile (workspace `Cargo.toml`):
opt-level `"z"`, fat LTO and `panic = "abort"`, then runs `wasm-opt -Oz`.
The truck kernel, `cgmath`, `spade`, `robust`, `glam` and the
`supersolid-core`, `supersolid-cad` and `supersolid-render` crates stay at
opt-level 3: with everything at `"z"`, a profiled page load took 18.7 s
to a settled first frame instead of 4.3 s, almost all of it regenerating
the bracket in truck. With the
geometry code at 3, page load to a settled first frame is within 3% of a
build at opt-level 3 throughout (2.75 to 3.15 s against 2.71 to 3.05 s).

Rust 1.100.0, wasm-opt 117, with the modelling tools included:

| Build | Raw | gzip -9 | brotli -q 11 |
| --- | --- | --- | --- |
| Before: `release` (opt-level 3, thin LTO), `wasm-opt -O2` | 21.19 MiB | 7.69 MiB | 5.03 MiB |
| `web` profile at opt-level 3, `wasm-opt -O2` | 21.33 MiB | 7.75 MiB | 5.08 MiB |
| `web` profile at opt-level 3, `wasm-opt -Oz` | 20.71 MiB | 7.73 MiB | 5.08 MiB |
| `web` profile at `"s"`, `wasm-opt -Oz` (CAD 4x slower) | 17.28 MiB | 6.69 MiB | 4.48 MiB |
| `web` profile at `"z"`, `wasm-opt -Oz` (CAD 4x slower) | 15.55 MiB | 6.03 MiB | 4.11 MiB |
| Shipped: `web` profile, geometry at 3, `wasm-opt -Oz` | 17.17 MiB | 6.62 MiB | 4.49 MiB |
| `supersolid_web.js` glue | 170 KiB | 25 KiB | 21 KiB |

Fat LTO and `panic = "abort"` change almost nothing on their own
(`wasm32-unknown-unknown` already aborts on panic); the opt-level does the
work. `strip = true` is left out because it removes the `target_features`
section wasm-bindgen reads, and wasm-opt drops the names anyway.

Of the 18.5 MiB of code in the opt-level 3 build before wasm-opt, the
largest parts are the Studio (2.4 MiB), `core` and `alloc` generics
(2.8 MiB), `supersolid-core`
(1.6 MiB), GPUI (1.1 MiB), naga (0.9 MiB), wgpu, the font stack
(read-fonts, skrifa, harfrust: 1.6 MiB), serde and serde_json (0.9 MiB),
the STEP reader and writer (0.5 MiB) and the image codecs (1.0 MiB). GPUI
turns on every `image` codec itself, so trimming them needs a GPUI patch;
naga stays because GPUI's WebGL2 fallback translates its shaders with it. Serving brotli is
still the largest single saving (17.17 MiB down to 4.49 MiB on the wire).

## Startup and frame times

Chrome 158 headless on an Apple Silicon Mac, WebGPU on Metal, 1512x884 at
2x. Solid and Material Preview render at device pixels (2414x1572), Rendered
at logical pixels (1208x786), on the desktop too. Browser and desktop runs
were interleaved and only runs where nothing else was using the GPU are
given; the range is the spread of medians across three runs. The desktop
column is `navigation-bench` (wgpu's Metal backend, the same WGSL, frame
readback included).

| Measurement | Browser, frames read back | Browser, presented in place | Desktop |
| --- | --- | --- | --- |
| Solid orbit, per frame | 40.5 to 44.3 ms | 36.6 to 38.2 ms (GPU pass 34.8 to 35.7) | 24.6 ms |
| Material Preview orbit, per frame | 49.7 to 58.3 ms | 44.6 to 46.8 ms (GPU pass 42.8 to 45.0) | 30.0 ms |
| Rendered, per sample | 8.2 to 11.3 ms | 6.1 to 7.9 ms (GPU pass 5.3 to 7.0) | 7.3 ms |
| Rendered, to 128 samples | 1.4 s | 1.1 to 1.4 s | |
| Page load to Studio shown | 2.4 s | 2.4 to 2.5 s | |
| Page load to first viewport frame | 2.8 to 3.0 s | 2.9 s | |

Solid and Material Preview frames take 1.5 times as long as on the
desktop, Rendered samples about the same.

When another process keeps the GPU busy (on the test machine,
`mediaanalysisd` or the WebKit GPU process at close to 1000 ms of GPU time
per second), both sides slow down by the same order: 165 to 195 ms per
Solid frame natively and 230 to 340 ms in Chrome. Numbers taken under such
load, including the status bar's, say little about the build.

The page itself stays responsive while orbiting: page frames are 16.7 ms
at the median and the main thread is mostly idle. The status bar's timer
shows the last viewport frame time, as on the desktop.

`globalThis.supersolidRenderStats` holds the last 240 viewport frames (total
milliseconds, time until the GPU finished, GPU pass time from timestamp
queries, mode, samples, size) for anyone who wants to measure further.

## How it is put together

| File | Role |
| --- | --- |
| `crates/supersolid-web/src/lib.rs` | The `#[wasm_bindgen] start()` export: registers the WebMCP tools, then `gpui_platform::web_init()` and `single_threaded_web().with_assets(supersolid::Assets).run(...)` opening the Studio with `run_studio_with`; tool calls wait until the Studio is up. |
| `crates/supersolid-web/src/tools.rs` | The WebMCP tool table and dispatcher: JSON in, JSON out, no browser code, tested natively. |
| `crates/supersolid-web/src/host.rs` | Runs the tools against the live Studio (`StudioHandle`), waits for the GPU for `render_viewport_png`, records every call in the agent log. |
| `crates/supersolid-web/src/webmcp.rs` | The browser bridge: `registerTool`, cancellation through the caller's `AbortSignal`, `window.supersolid.callTool`, the agent-call events. |
| `crates/supersolid-app/src/platform/` | What differs per platform, behind one interface: `native.rs` and `web.rs` (file pickers, saving, preferences, autosave storage, text tuning), and `render_worker_web.rs` (the viewport renderer as an async task, presenting in place). |
| `vendor/gpui_renderer_wgpu/` | GPUI's wgpu renderer with three additions for the browser: its WebGPU device shared, atlas images backed by our textures, text rasterization options (`SUPERSOLID-PATCH.md`). |
| `crates/supersolid-app/src/app/web.rs`, `autosave.rs` | Restores the autosave on startup and keeps it current, and shows save failures in the status bar. `autosave.rs` decides when to save and what, and is tested natively. |
| `web/index.html` | Loading state, the canvas host, and errors for missing WebGPU, GPUI's own graphics failure, and a trapped module. |

The desktop build is unchanged: the web code is behind
`cfg(target_family = "wasm")`, and the native paths compile as before.

### The viewport

On the desktop, the viewport renderer runs on its own thread and blocks on
the GPU. A page cannot block and this build has no threads, so in the
browser the same renderer (`supersolid_render::Renderer`) runs as an async
task on the page's event loop. It is the same wgpu renderer and WGSL the
desktop uses by default, with the browser's WebGPU as its backend; Rendered
accumulates samples progressively.

Frames never leave the GPU. The renderer runs on GPUI's own WebGPU device,
which a patch to GPUI's wgpu renderer shares (`vendor/gpui_renderer_wgpu`,
see its `SUPERSOLID-PATCH.md`). Each frame stays in the renderer's film
texture, and that texture is registered as the pixels of a 1 x 1 stand-in
`RenderImage`, so GPUI samples the film directly when it composites the
window. A frame is done when the GPU says so (a timestamp query, or
`onSubmittedWorkDone`). If GPUI is on WebGL2 instead, the renderer makes a
WebGPU device of its own and reads frames back as before.

Before this, each frame was read back with `mapAsync`, swizzled to BGRA on
the CPU and uploaded again through GPUI's atlas: about 30 MB of copies per
2414x1572 frame, and a wait for the map on every frame. Presenting in place
took 3 to 13 ms off each Solid and Material Preview frame and 2 to 5 ms off
each Rendered sample (the table above).

What remains of the gap to the desktop is the compute pass itself. With
the same WGSL, GPU and dispatch, Chrome's pass (timestamp queries) takes
about 1.45 times as long as wgpu's native Metal frame, readback included.
The difference is in how Chrome turns WGSL into a Metal shader (Tint and
Dawn) against wgpu (naga). Turning off Dawn's robustness checks
(`--enable-dawn-features=disable_robustness`, Solid pass 35.6 ms) or
Chrome's background throttling (34.1 ms) made no measurable difference, and
neither did reading triangles in the shader by index rather than by value.

### Files

| Command | In the browser |
| --- | --- |
| Open (⌘O) | The File System Access picker where the browser has it (Chrome, Edge), otherwise a file input. The file is read into memory. |
| Save (⌘S), Save As (⇧⌘S) | The File System Access save picker, remembered per file so a later Save writes back to it; otherwise a download. |
| Import OBJ, STL, STEP | A picker, then the byte importers of `supersolid-core` and `supersolid-cad`. STL asks for units first, as on the desktop. |
| Export OBJ, STL, STEP | A save picker or a download. |
| Autosave | The scene is written to IndexedDB about a second after the last change (edits, undo, agent calls), at least every 30 seconds during steady work, and restored on reload, with the status "Restored your last session from this browser" and the unsaved mark it had. A camera move stores only the view. Selection, shading mode and undo history are not kept. |
| Preferences | `localStorage`. |

Pages and tests can set `globalThis.supersolidFiles.download = true` to
skip the File System Access pickers and always use the file input and
downloads; `globalThis.supersolidFiles.written` lists what was written.

The browser hides which folder a file is in. When a picked file has the name
of another one from the same tab, its path gets a numbered folder
(`2/part.supersolid`), so Save never writes to the wrong one. Messages show
only the name.

A stored session can be the only copy of the user's work, so it is never
written over unseen. One that this page cannot open, for example because a
newer page stored it, is copied to its own key (`unopened-` and the time it
was saved) and offered as a download. While a session cannot be read,
nothing is stored. Whenever the work on screen is not being kept, the title
bar says "Not saved in this browser" with the reason in its tooltip.

Two open tabs share the one stored session, and the last one edited holds it.
Turning the view in a tab does not take it back. When an edit replaces the
session of another tab, that tab's unsaved work moves to a key of its own
(`tab-` and an id, one for each tab). Once the tab is closed, the next page to
open offers that work as a download and moves it to an `unopened-` key. A Web
Lock held by each page tells which tabs are open.

## CAD in the browser

truck 0.6 builds and runs on `wasm32-unknown-unknown` unpatched; its random
numbers come through `getrandom` 0.2 with the `js` feature and its clock
through `chrono` with `js-sys`. In our crates:

- `supersolid-core`: file and atomic-write I/O is compiled out in the
  browser, with byte-based equivalents for every format
  (`Scene::to_bytes`/`from_bytes_with_notes`, `import_obj_bytes`,
  `import_stl_bytes`, `export_obj_bytes`, `export_stl_bytes`).
- `supersolid-cad`: the process host (`CadHost`, its thread and sink),
  `worker::serve_stdio` and the worker binary are compiled out, and
  `std::time::Instant` (which panics in the browser) becomes `web_time`.

`supersolid_cad::InProcessHost` runs the same request and response protocol
as the worker process, in the calling thread, through the same handler the
worker uses. `default_backend(sink)` picks the process host natively and
the in-process host in the browser. In the browser each queued job runs in
its own `setTimeout(0)` task, so the page paints and handles input between
jobs, and queued regenerations of one part are coalesced into the newest.

Limits, because nothing isolates the kernel:

- A panic is fatal. `wasm32-unknown-unknown` aborts on panic, so a kernel
  panic traps the whole module; the page shows "Supersolid stopped" and a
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
`cargo build -p supersolid --features offscreen-capture` and
`supersolid --ui-capture DIR workspace solid-mode rendered-object-tab`,
which renders the window offscreen (it works with the screen locked). The
browser half is `verify-web.mjs --size 1512x884 --scale 2`; join them with
`ffmpeg -i desktop.png -i web.png -filter_complex hstack both.png`.

Side by side at 1512x884, the layout, theme, title bar, tool rail,
outliner, inspector, Material tab preview, viewport overlays, gizmo, CAD
timeline and status bar match, as do the shaded viewport images in all
three modes. On a Mac the browser's title bar keeps the space where the
desktop window has its traffic lights, so the project title sits in the
same place.

Text is rasterized by GPUI's web text system (swash through cosmic-text)
instead of Core Text. Unhinted outlines with a slight faux-bold
(`platform::web::tune_text`, through the renderer patch) give panel labels
the weight they have on the desktop: in the outliner the browser has 1.03
times the desktop's bright text pixels, and the same total ink to within
1%. The shader code editor uses DejaVu Sans Mono, bundled with the browser
build, as Linux does.

What still differs:

- No window chrome: no traffic lights or rounded corners.
- Glyph shapes differ slightly at small sizes (different rasterizers).
- Rendered mode shows the raw path-traced image: Open Image Denoise is not
  available in the browser. `denoise` in
  `crates/supersolid-app/src/platform/render_worker_web.rs` is where a
  WebGPU denoiser plugs in.
- Solid and Material Preview frames take about 1.5 times as long (see the
  table above).

## Known gaps

- Only Chrome 158 has been checked, on macOS (WebGPU on Metal) and Linux
  (Vulkan). Safari, Firefox, Windows and mobile browsers are untested.
- WebGPU is required for the viewport. Under WebGL2 the UI runs but the
  viewport reports that it cannot render.
- Chrome's own File System Access pickers were not exercised by the
  automated check (they need a person). Stand-ins for them, the file input
  and the download paths were.
- An edit still encodes the whole scene on the page's thread when it is
  stored, so a very dense mesh holds up the page for a moment then.
- Saving through a picker or download finishes asynchronously; a failure
  shows in the status bar ("Could not save ...") a moment after the
  command, and a picker write that fails falls back to a download.
- Rendered-image export (PNG) and the Blender reference render are not
  available or not tested in the browser.
- The CAD kernel runs on the main thread without isolation (above).
- One autosave per origin: with two tabs open, only the last one edited is
  restored. Unsaved work of the other is offered as a download.
