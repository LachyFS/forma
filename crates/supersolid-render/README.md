# Supersolid renderer

Portable wgpu compute renderers, plus the legacy native Metal renderer, behind
one `Renderer` API. wgpu is the default everywhere: Metal on macOS, DirectX 12
on Windows, Vulkan on Linux and WebGPU in the browser. New rendering features
are written in WGSL only (`shader.wgsl`, `pathtrace.wgsl`, `preview.wgsl`,
`ibl.wgsl`); `shader.metal` is frozen. Native Metal stays selectable with `--renderer native-metal`.
Every backend implements all four modes, HDR lighting, and PNG export.

## Modes

| Mode | Behavior |
| --- | --- |
| Wireframe | Blender-style X-ray original polygon edges: bright opaque front edges with dimmed occluded edges, antialiased line widths; triangulation diagonals are excluded. |
| Solid | Depth-correct neutral clay shading under camera-relative studio lights. |
| Material Preview | Deterministic, single-frame image-based approximation of the OpenPBR material with filtered HDR reflections, diffuse irradiance and optional contact shading. |
| Rendered | Progressive OpenPBR path tracing with analytic lights, emissive meshes and the world or an importance-sampled environment (wgpu); no editor grid or selection decorations in the film. |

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
The material drives a split-sum GGX environment response and diffuse
irradiance. On wgpu the preview also approximates the OpenPBR layers: fuzz
and coat scale the base by the energy they keep, the coat tints, darkens and
roughens the base, anisotropy bends the reflection vector, thin film replaces
F0 with the film reflectance at the view angle, the split sum gets
multiple-scattering compensation, and glass applies its transmission color
per interface or by Beer-Lambert absorption over `transmission_depth`. In a
uniform white world a white base, coat, fuzz, anisotropic metal and thin film
each stay within 0.07 percent of 1 (`preview_layers_keep_a_white_furnace_bounded`).
Cached GPU textures contain the diffuse convolution, nine directional specular
roughness slices, and integrated BRDF lookup. Camera and material edits reuse
these textures.

Three built-in procedural HDR rigs provide Studio, Courtyard and Sunset lighting.
Custom Radiance `.hdr` panoramas are decoded as scene-linear float RGB and reduced
to a fixed lighting budget. Inputs are limited to 128 MiB, 16,384 × 8,192 pixels
and 32 megapixels; nonfinite, negative or excessively bright radiance is rejected.
Four prepared environments can remain cached across lighting changes.

Rotation and strength affect the selected environment. Background opacity and
blur affect only camera misses. The optional Scene World uses the project's
constant world radiance and ignores studio settings. Preview displays a surface's
own emission, without scene-emitter lighting or indirect color bounces. With
`PreviewSettings::scene_lights` (wgpu only; native Metal ignores it) the scene's
point, spot, sun and area lights add their direct light through the same OpenPBR
closure and light sampling as Rendered, with one shadow ray per light for each
of the four antialiasing samples; the four samples take rotated strata of an
area light, so its penumbra is soft. Under a black world a floor below each light
is within 0.1 percent of the closed-form irradiance
(`preview_scene_lights_match_closed_form_irradiance`). Contact
shading is a bounded ambient-occlusion approximation. Environment reflections do
not reflect nearby scene objects. Rendered remains available for full transport.

Preview completes after one frame regardless of path-tracing samples or bounce
limits. The worker sleeps after completion, and preview PNG export also needs
one frame. Preview settings never invalidate the Rendered film; scene-world edits
are ignored by studio-preview frame identity when Scene World is disabled.

## Transport and geometry

Rendered on wgpu runs the OpenPBR path tracer in `pathtrace.wgsl`; the
[material guide](../../docs/MATERIALS.md#openpbr-parameters) lists what each
lobe does. A shared evaluator applies embedded image maps and optional custom
Metal/WGSL code in both Material Preview and Rendered. See the material guide
for the shader contract, texture mapping, persistence and fallback behavior.

Every scattering vertex picks one light, samples it (next event estimation)
and combines it with BSDF sampling by the power heuristic. Lights are
invisible to camera rays, so a lamp does not draw itself in the film. Russian
roulette starts at the third bounce with survival equal to the throughput's
largest component, at least 0.05. The finite bounce limit (at most 32)
includes the final emission/escape evaluation, so direct-light estimates keep
their complementary MIS sample. `PathTracingSettings::indirect_clamp`
(default 10, as Cycles' Clamp Indirect) scales down any contribution that has
taken at least one bounce so the mean of its channels is at most the limit,
as Cycles does (Blender hands its kernel three times the setting to compare
with the sum); 0 disables it. Direct light is never clamped.

### Lights

Units follow Blender and Cycles; the formulas were checked against Cycles'
source and are measured by `rendered_lights_match_closed_form_irradiance`.

| Light | Emission |
| --- | --- |
| Point, spot | A sphere of `radius` with radiance P / (4 pi^2 r^2); with radius 0, intensity P / (4 pi). Spots mask that by the cone with a smoothstep over `spot_blend` and no extra cosine falloff. |
| Sun | Irradiance `energy` W/m^2 from a disk of angular diameter `sun_angle`, radiance E / (pi sin^2(angle / 2)). |
| Area | A one-sided rectangle or disk (ellipse) of `width` x `height`, radiance P / (pi A). Rectangles use spherical rectangle sampling (Urena et al. 2013). |
| Emissive mesh | Two-sided radiance `emission_luminance * emission_color`, triangles chosen by power and sampled by area. |
| Environment | The constant world color, or an equirectangular map importance sampled by luminance times sin(theta) through a row CDF and per-row CDFs. |

Light selection keeps two groups: local lights (points, spots, areas and
emissive triangles) chosen in proportion to power, and distant lights (suns
and the environment) in proportion to irradiance. Each group's share follows
the irradiance it is estimated to deliver at the centre of the scene bounds,
clamped to 10 to 90 percent. A spot is weighted like a point light of the same
power. There is no light tree, so scenes with many lights of very different
reach stay noisier than in Cycles.

The light table is one `array<u32>` (binding 3) with floats stored as their
bits, so no backend can canonicalize them. The albedo tables (binding 10, 32 x
32 x 18 RGBA32F, baked once per device by `bake_bsdf_tables`) and the
importance-sampled environment (binding 11) are textures, which keeps the
renderer within WebGPU's eight storage buffers per stage.

### Measured energy conservation and light units

White furnace (`tests/furnace.rs`): a closed white sphere in a uniform world of
radiance 1, 64 x 64 pixels, 256 samples, mean over the fully covered pixels.
Roughness 0 is bounded to 0.025 by the renderer. Measured on an Apple M4 Pro:

| Lobes | Mean | Error |
| --- | --- | --- |
| Lambert; EON roughness 1 | 0.9999; 1.0004 | 0.01; 0.04 % |
| Dielectric over diffuse, roughness 0 / 0.3 / 1 | 1.0001 / 1.0000 / 0.9999 | at most 0.01 % |
| Metal, roughness 0 / 0.3 / 1 | 0.9999 / 0.9982 / 0.9995 | at most 0.18 % |
| Metal, anisotropy 0.8, roughness 0.5 | 1.0039 | 0.39 % |
| Coat over dielectric; rough coat over metal | 1.0001; 0.9999 | 0.01 % |
| Fuzz over diffuse; over dielectric | 1.0000; 0.9996 | at most 0.04 % |
| Thin film over dielectric; over metal | 1.0001; 0.9984 | at most 0.17 % |
| Glass, roughness 0 / 0.3 / 1 | 0.9994 / 0.9868 / 0.9970 | 1.32 % worst |
| Glass with dispersion | 1.0012, 0.9977, 0.9995 (RGB) | 0.23 % |
| Thin-walled glass, roughness 0.2 | 0.9970 | 0.30 % |
| Glass with a scattering interior | 1.0005 | 0.05 % |
| Subsurface random walk; thin-walled | 0.9993; 0.9994 | 0.07 % |
| Everything at once | 0.9979 | 0.22 % |

The test fails above 2 percent. Rough glass loses the most; the 32-bounce
limit on long internal paths and the interpolated albedo tables are the
likely causes, not yet separated by measurement. Before the furnace existed,
rough glass measured 1.50 (refractions that landed above the surface were
counted twice) and anisotropic metal 0.94 (the compensation used the
geometric mean of the two alphas); both are fixed.

Light units (`tests/radiometry.rs`): a Lambertian floor of albedo 0.8 under
each light, against closed-form irradiance. Point (radius 0 and 0.1) and spot
lights are within 0.01 percent, the sun 0.00 percent, the rectangle, disk and
an emissive mesh matching the rectangle within 0.02 percent, and an HDRI sky
of radiance 3 at strength 0.5 within 0.27 percent.

Emission is two-sided radiance. In Rendered mode a float32 accumulation buffer
stores linear radiance, followed by exposure, the view transform and sRGB
encoding. No fabricated fill light is applied.

`RenderSettings::view_transform` chooses the display transform of Material
Preview and Rendered: Standard (the clipped sRGB encoding), AgX, or the fitted
ACES-style curve the renderer always used (the struct default; Solid and
Wireframe keep it). AgX reproduces Blender 5's "AgX Base" view analytically:
Rec.2020 inset, a log2 encoding from -10 to +6.5 stops around 0.18, the AgX
power sigmoid, a hue restore keeping 40 percent of the per-channel shift, the
outset and the sRGB display encoding. Over 3,598 test colours saved as 8-bit PNG
through Blender 5.0.1, it differs by 0.30 levels on average (grey ramp 0.10,
skin and sky 0.20); only the darkest channel of pure saturated primaries differs
by more, up to 19 levels, where Blender's 57-point LUT interpolates steeply. The
WGSL `view_display` and the CPU `view_transform.rs` used for denoised frames and
exports agree within one level (`cpu_and_gpu_view_transforms_agree`). Native
Metal always displays the ACES fit.

Adaptive sampling (`PathTracingSettings::noise_threshold`, 0 off) reads the
linear film back at each power-of-two sample count from 8 and, from 16 on,
compares it with the film at half the count using Cycles' per-pixel error:
the difference over the square root of the pixel's brightness. When the 99th
percentile is under the threshold, `Frame::converged` turns on and stays on
until the film restarts; callers stop requesting samples. Pixels are not
stopped individually.

The legacy native Metal renderer keeps its earlier transport: Lambert diffuse
and single-scattering isotropic GGX with Schlick Fresnel, the rough Glass BSDF,
the constant world and emissive meshes. It ignores lights, the OpenPBR lobes
and `PathTracingSettings`.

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

`Renderer::new()` honors `SUPERSOLID_RENDERER`, defaulting to `auto`.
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
with `cargo build -p supersolid-render --target wasm32-unknown-unknown`; the
pinned 1.92 toolchain is sufficient (wgpu 31 requires Rust 1.87).

Shader source is embedded in the executable. WGSL implements the existing Metal
transport equations and editor modes. Uniform layout, geometry fingerprints,
BVH construction, procedural lights and bounded HDR decoding are shared Rust.
Float32 environment sampling uses explicit interpolation, avoiding optional
float32 texture-filtering requirements on adapters. Preview lighting preparation
uses GPU compute and a bounded four-environment cache.

## Native Metal and wgpu Metal frame times

After the OpenPBR path tracer landed, the same test on the same machine and
profile measured wgpu Metal at 22.6 ms Solid, 25.2 ms Material Preview, 25.2
ms per Rendered sample and 20.1 ms for the empty scene at 2020 x 1390, against
11.4 / 11.6 / 17.2 / 11.0 ms for native Metal with hardware RT. Against the
table below, the Rendered sample costs 2.2 ms more while doing far more work
(lights, the layered BSDF, table lookups). Solid and the empty scene also rose
by 1.8 and 1.3 ms although their kernels were not deliberately changed; the
larger shared `Surface` struct is a suspect, not profiled. The
`material-gallery` binary measured 35.4 ms per sample for its 15-sphere scene
and 11.9 ms for the light study at 1280 x 720, and Material Preview at 29.2
and 15.9 ms per frame.

The table below is the earlier measurement, before the OpenPBR path tracer:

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
cargo test -p supersolid-render
cargo run -p supersolid-render --bin render-smoke -- artifacts/render 128
cargo run --release -p supersolid-render --bin navigation-bench -- artifacts/navigation
cargo run --release -p supersolid-render --bin navigation-bench -- artifacts/navigation-v8 docs/scenes/v8-engine.supersolid 2560 1600
cargo test --locked --release -p supersolid-render --lib accelerated_selection_navigation_benchmark -- --ignored --nocapture --test-threads=1
cargo test --locked --release -p supersolid-render --lib geometry_preparation_benchmark -- --ignored --nocapture
cargo test -p supersolid-render --test furnace -- --nocapture
cargo test -p supersolid-render --test radiometry -- --nocapture
cargo run --release -p supersolid-render --bin material-gallery -- artifacts/gallery 512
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

This is not yet Cycles feature parity. Not implemented: a light tree or
many-light sampling, path guiding, nested dielectric media, heterogeneous or
standalone volumes, displacement, alpha cutouts, adaptive sampling, motion
blur and animation. Dispersion collapses a path to one wavelength, so
dispersive glass converges more slowly than clear glass. Very smooth
roughness values are bounded at 0.025 to avoid a delta BSDF singularity.
Rendered uses a software BVH in GPU compute; native preview acceleration does
not change its estimator or sample sequence. The application passes the
default `PathTracingSettings`, so it renders with the constant world until it
exposes an environment choice for Rendered.
