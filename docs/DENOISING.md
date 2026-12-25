# AI denoising

Supersolid uses **Open Image Denoise 2.4.1**, the open-source neural ray-tracing
filter also used by Blender. It works across the native Metal and wgpu renderers.
The Render inspector exposes independent **Viewport** and **Render export**
toggles, a viewport **Start sample** (8 by default), and Fast / Balanced / High
viewport quality. Both toggles default to on. Preferences are saved in `.supersolid`
projects and participate in undo/redo; older documents receive the defaults.

## Why Open Image Denoise

[Blender's sampling controls](https://docs.blender.org/manual/en/4.5/render/cycles/render_settings/sampling.html)
provide viewport and render denoising with guide passes and quality settings.
[OIDN's RT filter](https://www.openimagedenoise.org/documentation.html#rt)
accepts scene-linear HDR color, albedo, and signed shading normals, and supports
CPU and Apple, NVIDIA, AMD, and Intel GPUs. This makes it a better common backend
for Supersolid than the NVIDIA-specific OptiX denoiser. A hand-written spatial blur
would not provide the trained reconstruction that the requested AI workflow needs.

## Runtime installation and distribution

Normal platform bundle scripts include the complete official runtime, device
modules, and license notices. Building those bundles requires Python 3.12+ and
network access on the first run. The installer pins the official release and
verifies its published SHA-256 digest before unpacking; archives are cached under
`target/oidn-cache`. Application startup and rendering make no network requests.

For source development:

```sh
python3 scripts/setup-denoiser.py
cargo run --locked -p supersolid
```

For a release build, use `--output-dir target/release/oidn`. The default respects
`CARGO_TARGET_DIR`. The installed layout is `<executable-dir>/oidn/lib` on Unix
and `<executable-dir>/oidn/bin` on Windows. Preserve these directory names when
moving the runtime: upstream libraries depend on their relative paths. Tests in
Cargo's `deps` directory also find the parent profile's runtime.

macOS application bundles keep the runtime in `Contents/Frameworks/oidn/lib`
and its notices and documentation in `Contents/Resources/oidn`, so code signing
can validate code separately from data. CMake and pkg-config development metadata
is excluded from the bundle; the native libraries are signed before the app.

A custom OIDN 2.4+ installation can be selected with `SUPERSOLID_OIDN_LIBRARY`, set to
the **full path to the main library**, including its filename. The override is
strict; a broken override does not silently load another runtime. Supported
prebuilt host packages are Linux x86-64, Windows x64, and macOS Apple Silicon
and Intel. Other architectures require a source-built OIDN runtime.

OIDN selects its likely fastest supported device and falls back to CPU if GPU
initialization fails. CPU inference uses half the available CPU threads to leave
capacity for the editor. An unavailable runtime leaves the viewport showing the
fast GPU preview below (or original samples, with it off) and reports its status
in the inspector. A requested denoised
export fails explicitly instead of silently saving an undenoised image. Install
or repair the runtime and restart Supersolid, or disable Render export denoising to
save original samples.

## Render and scheduling contract

Both shaders accumulate albedo and world-space shading normals from the exact
same jittered primary hits as beauty. Misses use unit albedo and zero normals;
surface albedo uses the evaluated material color, including image textures,
custom shader output and metallic reflectivity. Glass uses unit albedo. Shading
normals include normal maps and custom shader changes. Compiler diagnostics are
preserved on denoised frames. The portable backend packs both guides into one
storage binding to remain within the eight-buffer limit alongside material data. Normals retain their signed components. Guide sums reset,
resize, and resume with the original Monte Carlo film. Preview modes use tiny
placeholder bindings and perform no guide work.

The renderer reads normalized float passes only at denoising checkpoints. The
viewport queues the first eligible sample, then approximately doubles the sample
count between passes, and always queues the final sample (even if the target is
below Start sample). If inference is busy, intermediate checkpoints are skipped.
One dedicated thread owns a persistent OIDN device, model/filter state and reusable
buffers; the mailbox holds at most one active and one pending image. Camera/scene
changes discard pending snapshots and reject old completions. In-flight inference
can finish without blocking navigation or the render worker.

Once a clean image arrives, it stays visible while the original film refines;
the UI reports both the accumulated sample count and the displayed denoising
sample count. Turning denoising off restores the original film, including at the
sample cap, without retracing. Changing denoising settings does not enter the
accumulation identity. Final export uses an independent scene/renderer snapshot,
High quality, and separately prefiltered albedo/normal passes with `cleanAux=true`.
Viewport guides are noisy antialiased estimates, so `cleanAux=false` is essential.

Denoising happens **before exposure, the ACES fit and sRGB encoding**. Only display
pixels change. `Renderer::render`, `read_linear_pixels`, and `export_png` retain
their raw contracts. `read_denoise_input`, `Denoiser::denoise_frame` and
`Renderer::export_denoised_png` expose explicit denoising for other consumers.

Denoised display frames own immutable RGBA pixels, including on macOS. Native raw
frames retain the existing zero-copy NV12 path; denoising checkpoints incur float
readback and clean-frame upload. OIDN uses its own device buffers, with explicit
copies for cross-device compatibility. Zero-copy Metal/Vulkan interop is a future
optimization. The current filter is spatial, not temporally stabilized, and can
soften reflections, details seen through glass, or small details at very low
sample counts. Guide capture uses the first surface hit. More samples still
improve quality; adaptive sampling and temporal denoising are not implemented.

## Fast GPU preview

Between the first samples and the first Open Image Denoise pass, and in browsers,
which have no OIDN runtime, Rendered frames go through a fast GPU denoiser
(`gpu_denoise.wgsl`, the **Fast preview** switch under Viewport, on by default).
It is an edge-aware a-trous wavelet filter (Dammertz et al. 2010) with SVGF's
variance-guided luminance weights (Schied et al. 2017):

1. Prepare divides the film's color by its albedo guide (floored at 0.02) and
   packs albedo and an octahedral normal into 8 bytes per pixel.
2. Variance estimates the luminance variance of that irradiance over a 5 x 5
   window of the same surface.
3. Five a-trous levels (spacing 1, 2, 4, 8 and 16 pixels) apply a 5 x 5
   B3-spline kernel whose taps stop at normal (cosine to the 64th power) and
   albedo edges and at luminance differences beyond four standard deviations
   of the local noise. Variance propagates through each level.
4. Finish multiplies the albedo back, tone maps and composites the selection
   outline into the display texture.

Only the display changes: the film keeps accumulating, and exports, OIDN and
`read_linear_pixels` see original samples. On native, the render worker stops
the preview once an OIDN pass of the current view is on screen, so it costs
nothing after that; without the OIDN runtime it keeps running. Edit overlays
(component wireframes) turn it off as they do OIDN. The legacy native Metal
renderer ignores it.

Each pass has its own GPU timestamps where the adapter supports them:
`Frame::gpu_denoise_ms`, the inspector status ("Fast preview N ms") and, in
browsers, `supersolidRenderStats.last.denoise_ms` report it. On an idle M4 Pro
the filter costs 4.5 ms per 1280 x 720 frame (median of 39 frames, three
runs within 0.02 ms): prepare 0.3 ms, variance 0.5 ms, about 0.7 ms per
a-trous level and 0.2 ms to finish. Apple GPUs sometimes leave a pass's
timestamps unwritten; that frame then reports no denoiser time.

```sh
cargo test --locked -p supersolid-render --test denoise gpu_denoiser -- --include-ignored --nocapture
```

`gpu_denoiser_smooths_the_display_and_never_the_film` requires that the filter
leaves the film bit-identical, cuts the 4-sample display's error against a
512-sample reference and removes most of its excess high-frequency energy. The
ignored `gpu_denoiser_cost_per_frame` prints the cost at 1280 x 720.

## Reproducible checks

```sh
python3 scripts/setup-denoiser.py
cargo test --locked --workspace -- --test-threads=1
cargo test --locked -p supersolid-render --test denoise_runtime -- --ignored
cargo run --locked -p supersolid-render --bin denoise-smoke -- artifacts/denoise 8
```

The explicit runtime test checks HDR noise reduction, guide edge placement,
Fast/Balanced/High modes, accurate prefiltering, buffer reuse and resize, alpha,
black images and source preservation. The GPU guide test checks actual primary
surface values, film reset, sample-cap toggles, resumed sampling and mode changes.
The smoke binary writes raw/denoised PNGs, a 256-sample reference and numerical
linear-RGB MSE, and fails if denoising does not materially reduce reference error.

`SUPERSOLID_SMOKE_DENOISE=1 supersolid --smoke-test artifacts/app-denoise` additionally
exercises the real GPUI controls, final viewport result, raw toggle at the cap,
undo, quality changes, navigation during inference and a denoised PNG export.
