# Surface shaders and image textures

Select a mesh, then choose **PBR**, **Glass**, or **Custom** under **Surface** in
the inspector. Material Preview and Rendered use the same textures and custom
surface function. Solid and Wireframe retain their modelling display.

Every material is an [OpenPBR Surface 1.1](https://academysoftwarefoundation.github.io/OpenPBR/)
parameter set; see [OpenPBR parameters](#openpbr-parameters). The inspector
does not yet expose every parameter. All of them are saved in `.mallow`
projects and are available through `meshmallow_core::Material` and
`MaterialPreset`.

- **PBR** combines diffuse shading with metallic/roughness GGX reflection. IOR
  controls dielectric reflectance; metallic surfaces use their base color.
- **Glass** starts with a white tint, roughness 0.06 and the material's IOR
  (1.5 by default). It is `transmission_weight` 1 with the base color as the
  transmission color. Rendered samples rough dielectric reflection and
  refraction, including total internal reflection. Use a closed mesh for a
  solid glass object. Without a transmission depth the tint applies at each
  transmitted interface; with one it is absorbed along the path inside.
- **Custom** opens a multiline code editor. Native Metal uses Metal code; wgpu
  (Vulkan, DirectX 12 or Metal) uses WGSL. **Compile & apply** (⌘Return on macOS,
  Ctrl+Return on Windows/Linux)
  validates both rendering entry points on a background executor. Compiler errors
  appear below the code with file/line diagnostics. A failed compile leaves the
  applied material and document history intact. Apply creates one undo step;
  ⌘Z / Ctrl+Z inside the editor edits the draft's separate undo history.

Switching shader types or color presets retains image slots and saved custom
code. Glass initializes its tint/roughness when selected. Color presets return
the material to PBR. Editing a linked material changes all objects sharing it.

## OpenPBR parameters

Field names follow the OpenPBR specification in snake_case. Colors are linear
RGB in 0 to 1, weights and roughnesses are 0 to 1, lengths are metres and the
thin-film thickness is in micrometres. Projects written before OpenPBR load
unchanged: `metallic`, `roughness` and `ior` are read as `base_metalness`,
`specular_roughness` and `specular_ior`, and an RGB `emission` becomes
`emission_luminance` times `emission_color`. Invalid values are rejected with
the name of the field.

| Group | Fields |
| --- | --- |
| Base | `base_weight`, `base_color`, `base_metalness`, `base_diffuse_roughness` |
| Specular | `specular_weight`, `specular_color`, `specular_roughness`, `specular_roughness_anisotropy`, `specular_ior` |
| Transmission | `transmission_weight`, `transmission_color`, `transmission_depth`, `transmission_scatter`, `transmission_scatter_anisotropy`, `transmission_dispersion_scale`, `transmission_dispersion_abbe_number` |
| Subsurface | `subsurface_weight`, `subsurface_color`, `subsurface_radius`, `subsurface_radius_scale`, `subsurface_scatter_anisotropy` |
| Coat | `coat_weight`, `coat_color`, `coat_roughness`, `coat_roughness_anisotropy`, `coat_ior`, `coat_darkening` |
| Fuzz | `fuzz_weight`, `fuzz_color`, `fuzz_roughness` |
| Thin film | `thin_film_weight`, `thin_film_thickness`, `thin_film_ior` |
| Emission | `emission_luminance`, `emission_color` (scene-linear radiance, 1 matches Blender's strength 1) |
| Geometry | `geometry_opacity`, `geometry_thin_walled`, `geometry_tangent_rotation` |

`MaterialPreset` provides gold, copper, brushed aluminum, car paint, clear
glass, dispersive crystal, jade, wax, skin, velvet, soap bubble, oil slick,
rubber and ceramic. Metal presets use F0 and F82 tint values derived from
measured complex indices of refraction.

### How each renderer evaluates them

**Rendered on wgpu** (the default on every platform) runs the OpenPBR path
tracer in `pathtrace.wgsl`:

- Fuzz over coat over a mix of metal and dielectric. The dielectric is a GGX
  specular interface over transmission, diffuse and subsurface. Layers combine
  by albedo scaling: each layer passes on the energy it does not reflect,
  using directional albedo tables baked on the GPU at startup.
- GGX with bounded visible-normal sampling (Eto and Tokuyoshi 2023) and
  anisotropy along the tangent. Metals use the F82-tint Fresnel with
  Kulla-Conty multiple-scattering compensation; rough transmission is
  normalized by its single-scattering albedo (Turquin 2019).
- Diffuse roughness uses the energy-preserving Oren-Nayar model (EON). Fuzz is
  a Charlie sheen lobe normalized by its albedo; it is a stand-in for the
  LTC sheen in the OpenPBR reference, not that model.
- The coat absorbs along the refracted path, darkens the base by internal
  reflection (`coat_darkening`) and roughens the base as OpenPBR prescribes.
- Thin film uses Belcour and Barla 2017 (the Khronos iridescence
  formulation) on the dielectric and metal Fresnel.
- Dispersion: when a path first meets a dispersive surface it picks one
  wavelength between 380 and 720 nm and carries it from then on, with the IOR
  from a Cauchy fit through `specular_ior` at 587.6 nm and an Abbe number of
  `transmission_dispersion_abbe_number / transmission_dispersion_scale`.
  Individual samples may be negative in RGB; only their average is
  meaningful.
- Subsurface is a random walk inside the mesh, like Cycles' random walk, with
  per-channel scattering distances `subsurface_radius *
  subsurface_radius_scale` turned into medium coefficients as in Chiang,
  Kutz and Burley 2016. The walk leaves through a diffuse exit. It needs a
  closed mesh.
- A transmissive material with `transmission_depth` above zero fills its
  interior with a homogeneous medium: `transmission_color` is the color after
  that depth, and `transmission_scatter` adds scattering with a
  Henyey-Greenstein phase function. Media do not nest.
- `geometry_thin_walled` treats the surface as a thin slab: transmission
  continues without refraction and subsurface becomes diffuse transmission.

Energy conservation is measured with white furnace tests
(`crates/meshmallow-render/tests/furnace.rs`): a white sphere in a uniform
white world must render as 1 for 24 lobe combinations. On an Apple M4 Pro the
worst case was rough glass at roughness 0.3, 1.32 percent dark; every other
combination was within 0.4 percent, and the test requires 2 percent.

**Material Preview** is a realtime image-based approximation: split-sum GGX
with multiple-scattering compensation, fuzz and coat layered by albedo, coat
tint and darkening, a bent reflection vector for anisotropy, thin-film F0,
specular weight and color, the metal F82 tint on the grazing term, subsurface
as diffuse in its own color, and glass with per-interface tint or
Beer-Lambert absorption when `transmission_depth` is set. There is no
dispersion, scattering inside media or subsurface transport in preview.

**Native Metal** (`--renderer native-metal`) is a legacy renderer. It reads
base color, metalness, roughness, IOR, emission and the Glass kind only;
every other OpenPBR parameter and the new light shapes are ignored there.

## Image textures

Each slot has an image picker and a remove button. PNG and JPEG files are decoded
in the background, and a failed or cancelled import leaves the material intact.
The filename and dimensions appear on the slot. Images are embedded in `.mallow`
projects; the source file can be moved or removed after import.

| Slot | Interpretation |
| --- | --- |
| Base color | sRGB converted to linear, multiplied by base color/tint |
| Roughness | Linear red channel, replaces the roughness value |
| Metallic | Linear red channel, replaces metallic weight (ignored by Glass) |
| Normal | Linear OpenGL tangent-space RGB, +Y; adjustable strength |
| Emission | sRGB converted to linear, multiplied by emission strength |

Color conversion happens before mip generation. Sampling uses repeat wrapping,
linear filtering between texels and mip levels, and an approximate ray footprint.
Embedded image alpha is retained but does not control surface opacity; use Glass
for transmission. There is no displacement, alpha-cutout or UV editing yet.

**Box**, **Sphere**, and **Plane XZ** generate coordinates from the mesh's local
bounding box, so moving/rotating an object does not slide the texture. Tile U/V
and offset U/V affect every slot and the custom shader's `input.uv`. Sphere mapping
is equirectangular. Generated box mapping has seams at projection boundaries.
Imported OBJ texture coordinates are not retained.

Images are limited to PNG/JPEG, 32 MiB compressed, 8192 pixels per dimension and
four megapixels per image. A scene may contain 64 MiB of decoded RGBA texture
references. Projects use base64 for image bytes; history shares immutable pixels
and counts them conservatively toward its memory budget.

## Custom shader contract

Enter a **function body** in the language shown by the editor. Meshmallow supplies the
function signature and WGSL return statement. Texture slots are sampled
first. `surface` contains the resulting values and `input` provides coordinates.
The source runs at each shaded intersection, including secondary rays and sampled
emitters in Rendered mode. This is a surface-parameter shader, not a replacement
for the path tracer or its BSDF sampling/PDF implementation.

| Value | Type / meaning |
| --- | --- |
| `input.uv` | `float2`, projected coordinates after tiling and offset |
| `input.generated` | `float3`, local bounding-box coordinates, usually 0–1 |
| `input.position` | `float3`, world position |
| `input.normal` | `float3`, normal after image normal mapping |
| `input.view_direction` | `float3`, direction toward the incident ray origin |
| `surface.color` | `float3`, linear base color or glass tint, 0–1 |
| `surface.emission` | `float3`, linear emitted radiance, 0–1,000,000 |
| `surface.roughness` | `float`, bounded to 0.025–1 in the renderer |
| `surface.metallic` | `float`, 0–1 |
| `surface.ior` | `float`, 1.01–3 |
| `surface.normal` | `float3`, normalized and checked against the visible hemisphere |
| `surface.glass` | `bool`, choose the glass BSDF instead of PBR |

In WGSL, `surface` also carries the OpenPBR fields under their material
names (for example `surface.coat_weight`, `surface.fuzz_color` or
`surface.transmission_depth`), with `surface.thin_walled` for
`geometry_thin_walled` and `surface.opacity` for `geometry_opacity`. Values a
custom body writes are clamped to their valid ranges. Metal custom code has
only the fields in the table.

Types in the table use Metal notation; WGSL uses `vec2<f32>`, `vec3<f32>` and
`f32` in place of `float2`, `float3` and `float`. The fields have the same meaning
on every backend. A material stores its source language with its body. Opening a
project on an incompatible renderer reports an error and uses textured PBR until
the code is adapted. The editor preserves existing code and identifies the
required language; pristine example bodies adapt to the selected renderer.

For example, keep the selected image texture and add stripes in Metal:

```cpp
float stripe = step(0.5f, fract(input.uv.x * 12.0f));
surface.color *= mix(float3(0.08f), float3(1.0f), stripe);
surface.roughness = mix(0.15f, 0.65f, stripe);
```

The equivalent WGSL body:

```wgsl
let stripe = step(0.5, fract(input.uv.x * 12.0));
surface.color *= mix(vec3(0.08), vec3(1.0), stripe);
surface.roughness = mix(0.15, 0.65, stripe);
```

A tinted glass shader in Metal:

```cpp
surface.glass = true;
surface.color = float3(0.9f, 0.98f, 1.0f);
surface.ior = 1.45f;
surface.roughness = 0.08f;
```

Code is limited to 64 KiB per material and 32 unique active custom functions per
scene. Identical functions share a dispatch entry. Pipelines are compiled only
when active source or its language changes; camera, texture and scalar edits reuse them. Applying
code swaps both pipelines together. Invalid source loaded from a project displays
compiler diagnostics and uses textured PBR as a fallback, allowing the document
to remain editable. Fixed code restores custom rendering on the next revision.
Nonfinite shader outputs fall back to the material values instead of contaminating
the film. Source is GPU code; successful compilation
does not guarantee a user-written function will finish or run cheaply.

Only applied code is saved. Closing the editor discards unapplied draft edits.
Version-3 projects store these materials and embedded images; version-1 and
version-2 projects migrate to PBR with empty texture slots.

## Preview and transport limits

Glass preview follows up to eight interfaces through scene geometry. Reflections
use the studio environment, and environment filtering approximates roughness;
rough transmitted scene objects are not blurred. Rendered on wgpu samples the
full OpenPBR model above. Not implemented: nested dielectric media (a medium
inside a medium), heterogeneous volumes, volumes without a surrounding mesh,
spectral rendering beyond the single dispersive wavelength, and caustic
guiding, so caustics through glass converge slowly.

The transport follows the dielectric model described in
[PBRT's Dielectric BSDF chapter](https://pbr-book.org/4ed/Reflection_Models/Dielectric_BSDF).
Native runtime compilation uses Metal's
[source library API](https://developer.apple.com/documentation/metal/mtldevice/makelibrary(source:options:)).

Run `cargo test --locked -p meshmallow-core` for persistence and validation tests, and
`cargo test --locked -p meshmallow-render --lib` for CPU mip/source/geometry tests.
`cargo test --locked -p meshmallow-render` runs actual GPU texture, glass, custom
compilation, fallback and recovery regressions on the selected backend, plus
the furnace and light-unit tests on wgpu. Add `-- --nocapture` to
`--test furnace` to print the measured table. `cargo run --release -p
meshmallow-render --bin material-gallery -- <dir> 512` renders every preset
in Rendered and Material Preview for visual review. Use
`MESHMALLOW_RENDERER` to choose a backend. Shader translation tests generate SPIR-V,
MSL and HLSL on any host. Native Metal output still requires a Mac; cross-target
Rust checks do not compile native Metal source.
