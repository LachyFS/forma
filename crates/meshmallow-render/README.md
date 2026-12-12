# Meshmallow renderer

Portable wgpu compute renderers, plus the legacy native Metal renderer, behind
one `Renderer` API. wgpu is the default everywhere: Metal on macOS, DirectX 12
on Windows, Vulkan on Linux and WebGPU in the browser. New rendering features
are written in WGSL only (`shader.wgsl`, `preview.wgsl`); `shader.metal` is
frozen. Native Metal stays selectable with `--renderer native-metal`.
Every backend implements all four modes, HDR lighting, and PNG export.

## Modes

| Mode | Behavior |
| --- | --- |
| Wireframe | Blender-style X-ray original polygon edges: bright opaque front edges with dimmed occluded edges, antialiased line widths; triangulation diagonals are excluded. |
| Solid | Depth-correct neutral clay shading under camera-relative studio lights. |
| Material Preview | Deterministic, single-frame metallic/roughness IBL with filtered HDR reflections, diffuse irradiance and optional contact shading. |
| Rendered | Progressive scene world and mesh-emission path tracing; no editor grid or selection decorations in the film. |

Wireframe uses transparent faces with X-ray edges; Material Preview
has its own immediate shading pipeline; Rendered performs progressive path tracing.

## Material Preview

Primary visibility uses the same triangle geometry and smooth normals as the
other modes. On the native macOS backend with devices supporting Metal ray tracing, a cached primitive acceleration
structure handles preview primary, antialiasing and AO rays. Other native devices and all wgpu backends use the same BVH in GPU compute.
Native accelerated preview uses a second cached acceleration structure containing
only the selected object's triangles. Selection rays use opaque any-hit queries,
keeping the software BVH traversal stack out of the accelerated preview kernel.
Solid uses a dedicated kernel with the same cached primary and selection
acceleration structures. Other modes and backends use the shared BVH filtered
to the selected object.
Both approaches keep the outline visible through occluders without following
their contours.
Both preview paths keep four fixed antialiasing samples and eight
nearest-hit contact rays; navigation never reduces resolution or sampling quality.
The acceleration structure is built only when needed after geometry changes and
is reused by camera updates. The selected-object structure is also reused across
camera updates and deselection; selecting a different object replaces it.
Solid and Material Preview share these structures across mode switches.
Opaque built-in materials use specialized preview pipelines without glass
continuation state. Untextured opaque scenes also omit texture sampling state;
glass and custom shaders keep the full material pipeline.
Both Metal and wgpu skip UV/texture derivative preparation for untextured built-in
materials. Custom shaders always receive their complete coordinate inputs.
This follows [Metal's acceleration-structure model](https://developer.apple.com/documentation/metal/ray-tracing-with-acceleration-structures).
Actual base color, metallic weight, roughness and visible emission
drive a split-sum GGX environment response and diffuse irradiance. Cached GPU
textures contain the diffuse convolution, nine directional specular roughness slices,
and integrated BRDF lookup. Camera and material edits reuse these textures.

Three built-in procedural HDR rigs provide Studio, Courtyard and Sunset lighting.
Custom Radiance `.hdr` panoramas are decoded as scene-linear float RGB and reduced
to a fixed lighting budget. Inputs are limited to 128 MiB, 16,384 × 8,192 pixels
and 32 megapixels; nonfinite, negative or excessively bright radiance is rejected.
Four prepared environments can remain cached across lighting changes.

Rotation and strength affect the selected environment. Background opacity and
blur affect only camera misses. The optional Scene World uses the project's
constant world radiance and ignores studio settings. Preview displays a surface's
own emission, without scene-emitter lighting or indirect color bounces. Contact
shading is a bounded ambient-occlusion approximation. Environment reflections do
not reflect nearby scene objects. Rendered remains available for full transport.

Preview completes after one frame regardless of path-tracing samples or bounce
limits. The worker sleeps after completion, and preview PNG export also needs
one frame. Preview settings never invalidate the Rendered film; scene-world edits
are ignored by studio-preview frame identity when Scene World is disabled.

## Transport and geometry

The PBR surface model combines energy-partitioned Lambert diffuse and
single-scattering isotropic GGX, with Schlick Fresnel and configurable dielectric IOR (1.5 by default).
Glass adds a rough GGX dielectric BSDF with exact Fresnel, refraction, total
internal reflection, matched sampling/PDFs and radiance IOR scaling.
A shared evaluator applies embedded image maps and optional custom Metal/WGSL code
in both Material Preview and Rendered. Preview follows glass interfaces through
scene objects and uses environment reflections; Rendered samples full light paths.
See the [material guide](../../docs/MATERIALS.md) for the shader contract, texture
mapping, persistence and fallback behavior.
GGX uses visible-normal sampling. Every scattering vertex samples finite area
emitters and the environment, combining each with BSDF sampling via power-
heuristic multiple importance sampling. Russian roulette starts after four
scattering events. The finite bounce limit includes the final emission/escape
evaluation so direct-light estimates retain their complementary MIS sample.

Emission is two-sided radiance. The world is a constant linear RGB radiance.
In Rendered mode, a float32 accumulation buffer stores linear radiance, followed
by exposure, a fitted ACES-style tone curve and sRGB encoding. No firefly clamp
or fabricated fill light is applied to Rendered mode.

A CPU-built binned-SAH BVH indexes transformed triangles; GPU traversal visits
nearer nodes first. A 48-level build cap fits the 64-entry traversal stack, with
a conservative exhaustive fallback if an invalid tree ever overflows it.
Polygon boundaries and 45-degree normal creases are preserved. Geometry and GPU
buffers persist across samples and camera moves. A scene revision triggers a
geometry fingerprint; an unchanged fingerprint avoids rebuilding or uploading.

## AI denoising

Rendered accumulates antialiased albedo and signed world-space normal guides
with the beauty film. Open Image Denoise processes normalized HDR snapshots
before the display transform, leaving the estimator unchanged. The application
uses asynchronous viewport updates and High quality final exports with accurate
guide prefiltering. `read_denoise_input` and `export_denoised_png` provide explicit
APIs; raw `render`, `read_linear_pixels` and `export_png` behavior is unchanged.
See [the denoising design, setup and tests](../../docs/DENOISING.md).

## Backend selection

`Renderer::new()` honors `MESHMALLOW_RENDERER`, defaulting to `auto`.
`Renderer::with_backend(Backend::Wgpu)` chooses wgpu's platform API;
`Backend::Metal`, `Backend::Dx12`, `Backend::Vulkan` and `Backend::NativeMetal`
select an explicit implementation. `backend()` and `device_name()` report the
actual selection. Unavailable APIs return an actionable error.

The crate uses wgpu 31 and also compiles for `wasm32-unknown-unknown`, where
wgpu's `webgpu` feature selects the browser's WebGPU (`Backend::WebGpu`). The
browser cannot block, so it has only the asynchronous entry points:
`Renderer::new_async`, `Renderer::with_backend_async`, `Renderer::render_async`,
`Renderer::read_linear_pixels_async` and `Backend::validate_custom_shaders_async`.
Native builds keep the blocking versions, which drive the same futures with
`pollster` after `Device::poll` completes the GPU work. Native Metal, the Open
Image Denoise loader (`libloading`), PNG export to the file system and the
`render-smoke`/`navigation-bench`/`denoise-smoke` tools are native-only; in the
browser `Denoiser::new` returns an error and the raw film is shown. Error
scopes cannot be awaited synchronously in the browser, so WebGPU validation
errors appear in the console instead of the returned `Result`. Check the build
with `cargo build -p meshmallow-render --target wasm32-unknown-unknown`; the
pinned 1.92 toolchain is sufficient (wgpu 31 requires Rust 1.87).

Shader source is embedded in the executable. WGSL implements the existing Metal
transport equations and editor modes. Uniform layout, geometry fingerprints,
BVH construction, procedural lights and bounded HDR decoding are shared Rust.
Float32 environment sampling uses explicit interpolation, avoiding optional
float32 texture-filtering requirements on adapters. Preview lighting preparation
uses GPU compute and a bounded four-environment cache.

## Native Metal and wgpu Metal frame times

Measured on an Apple M4 Pro with the ignored `native_and_wgpu_frame_time_breakdown`
test (dev profile, which builds this crate and its dependencies at opt-level 2).
It renders the default scene with the first object selected, orbiting the camera
every frame, so each Rendered frame is one fresh path-traced sample. The three
renderers alternate per frame; medians of 40 frames after 8 warm-up frames. Other
GPU work was running on the machine, so treat differences under about 1 ms as
noise.

| Mode, 2020 x 1390 | native Metal (hardware RT) | native Metal (software BVH) | wgpu Metal |
| --- | --- | --- | --- |
| Solid | 11.4 ms | 20.7 ms | 20.8 ms |
| Material Preview | 11.5 ms | 21.6 ms | 23.3 ms |
| Rendered (per sample) | 18.0 ms | 17.6 ms | 23.0 ms |
| Solid, empty scene | 11.2 ms | 19.2 ms | 18.8 ms |

At 1010 x 694 the same rows were 3.2 / 6.1 / 6.2, 3.2 / 6.3 / 6.8, 5.1 / 5.1 / 5.9
and 3.1 / 5.5 / 5.5 ms, so every cost scales with pixel count.

wgpu Metal is about twice as slow as the default native Metal kernels in Solid
and Material Preview. It matches native Metal when native Metal uses the same
software BVH, so the gap is native Metal's hardware ray-tracing kernel, not
wgpu. The empty scene shows the gap is not triangle traversal: those modes spend
most of their time on the four antialiasing rays, outline probes, the eight
selected-object silhouette rays and the grid, and the software kernels pay for
them even with no geometry. A likely cause is the software traversal's
64-entry per-thread stack reducing GPU occupancy; this was not profiled. wgpu
exposes no portable ray-query API on Metal, so closing the gap means a smaller
traversal stack or fewer overlay rays in WGSL.

Rendered uses the software BVH on both implementations, and wgpu is about 5 ms
slower at 2020 x 1390 (0.8 ms at a quarter of the pixels). That matches the
per-frame RGBA readback and CPU copy (11.2 MB at full size) that native Metal
avoids with its IOSurface display.

## Display and lifetime

`Renderer` belongs to a render worker. `render` waits for one GPU sample and
returns a completed `Frame`; it must not run on the GPUI event loop. The app can
publish frames through a bounded channel. Camera, world, dimensions, exposure,
mode and bounce count reset Rendered accumulation; viewport overlays reset only
the modes that display them. Raising the Rendered sample target
resumes it. Increment the scene revision after geometry or material changes.

On native Metal, the RGBA film is GPU-converted to full-range BT.601 NV12 because GPUI 0.2.2's
macOS compositor explicitly requires that pixel format. An IOSurface-backed
CoreVideo pixel-buffer pool supplies the two Metal output planes. Frames retain
their pixel buffer; the renderer never overwrites a published frame. Metal
texture wrappers remain alive through GPU completion. The pool can recycle
storage after consumers release it. Normal display performs no CPU pixel copy.
Odd render dimensions round up to even dimensions for 4:2:0 chroma.

wgpu keeps geometry and accumulation resident on the GPU. After each completed
sample it copies the RGBA8 display film into a reusable aligned staging buffer,
unpads the rows, and publishes immutable `Arc<[u8]>` pixels. The app prepares a
BGRA `RenderImage` on the worker and uploads it through GPUI's image compositor.
Old atlas entries are removed as frames are replaced. This portable display
path adds a CPU transfer and texture upload per frame; it is not zero-copy.
Retained frames remain valid through resize and renderer destruction.

`Frame` exposes `width()`, `height()`, `rgba()`, and, on macOS, `native_surface()`.
Use `same_surface()` to test allocation identity without comparing pixels.
`read_linear_pixels()` explicitly returns normalized scene-linear RGBA for
numerical checks. GPU allocation, validation, mapping, and completion errors are
returned as `Result` errors. The portable renderer checks adapter limits before
allocating geometry or film storage.

`export_png` saves the full-resolution RGB film, preserving RGB chroma rather
than exporting the subsampled native display surface. Native Metal reads the film
on demand; wgpu reuses the completed RGBA readback. Export saves the
current mode and its current sample count.

## Validation

```sh
cargo test -p meshmallow-render
cargo run -p meshmallow-render --bin render-smoke -- artifacts/render 128
cargo run --release -p meshmallow-render --bin navigation-bench -- artifacts/navigation
cargo run --release -p meshmallow-render --bin navigation-bench -- artifacts/navigation-v8 docs/scenes/v8-engine.mallow 2560 1600
cargo test --locked --release -p meshmallow-render --lib accelerated_selection_navigation_benchmark -- --ignored --nocapture --test-threads=1
cargo test --locked --release -p meshmallow-render --lib geometry_preparation_benchmark -- --ignored --nocapture
```

The tests execute the selected backend’s real GPU kernels and cover film reset/resume, mode behavior,
black-world lighting, preview/world independence, BVH enclosure/coverage,
original edges, nonuniform-scale smoothing, retained surface handoff, and
floating-point radiometry. Dedicated preview tests cover single-frame completion,
material changes, environment controls, emission isolation, HDR validation and
failed-import recovery. Hardware/software comparisons cover two-sided and transformed
geometry, contact AO, selection occlusion, cache lifetime, empty scenes and Rendered
compatibility. The navigation benchmark measures 40 warmed camera updates at
2020 × 1390 and reports median/p95 latency without imposing device-specific thresholds.
The native selection benchmark alternates the previous software-selection kernel
and the accelerated-selection kernel over those same camera updates. Both use
accelerated primary/AO rays, isolating the selection change. Native regression
tests compare the two paths through occlusion, torus holes, projection changes,
deselection, hidden/deleted objects and acceleration cache invalidation.
The CPU geometry benchmark alternates the previous and current preparation paths
across default, V8, linked-instance and dense-grid scenes, including BVH building
and destruction. Differential tests compare triangle bytes, BVH nodes and light
indices exactly across transforms, materials, creases, visibility and mesh edits.
The smoke tool
writes all four modes to PNG and reports measured sample cost. The shared tests run on all three operating systems. Native acceleration and
Metal/wgpu parity tests run on macOS. Shader tests validate WGSL and generate
SPIR-V, MSL and HLSL without a GPU. See [platform validation](../../docs/PLATFORMS.md).

## Deliberate scope

This is a foundational path tracer, not Cycles feature parity. Volumes,
nested dielectric media, subsurface scattering, anisotropy, displacement, alpha
cutouts, adaptive sampling, motion blur and animation are not yet
implemented. Very smooth roughness values are bounded at 0.025 to avoid a delta
BSDF singularity. GGX uses single scattering, so rough metals lose the energy
that a multiple-scattering model would recover. Mesh lights are sampled uniformly
by triangle, which is unbiased but can be noisy for uneven emitter tessellation.
Rendered uses a software BVH in GPU compute; native preview acceleration does not change
its estimator or sample sequence.
