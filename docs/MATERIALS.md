# Surface shaders and image textures

Select a mesh, then choose **PBR**, **Glass**, or **Custom** under **Surface** in
the inspector. Material Preview and Rendered use the same textures and custom
surface function. Solid and Wireframe retain their modelling display.

Every material is an [OpenPBR Surface 1.1](https://academysoftwarefoundation.github.io/OpenPBR/)
parameter set; see [OpenPBR parameters](#openpbr-parameters). The inspector
does not yet expose every parameter. All of them are saved in `.supersolid`
projects and are available through `supersolid_core::Material` and
`MaterialPreset`.

- **PBR** combines diffuse shading with metallic/roughness GGX reflection. IOR
  controls dielectric reflectance; metallic surfaces use their base color.
- **Glass** starts with a white tint, roughness 0.06 and the material's IOR
  (1.5 by default). It is `transmission_weight` 1 with the base color as the
  transmission color. Rendered samples rough dielectric reflection and
  refraction, including total internal reflection. Use a closed mesh for a
  solid glass object. Without a transmission depth the tint applies at each
  transmitted interface; with one it is absorbed along the path inside.
- **Custom** opens the **Code** tab of the bottom dock (see
  [Shader code](#shader-code)). WGSL is the shading language on every wgpu
  backend (Vulkan, DirectX 12, Metal and the browser). The legacy native Metal
  renderer (macOS only, no new features) still takes Metal code.

Materials can also be built as a node graph in the dock's **Nodes** tab; see
[Node graphs](#node-graphs). A graph compiles to the same WGSL custom code, so
everything below about custom code applies to graphs too.

Switching shader types or color presets retains image slots and saved custom
code. Glass initializes its tint/roughness when selected. Color presets return
the material to PBR. Editing a linked material changes all objects sharing it.

## Material slots

A mesh or part object has an ordered list of material slots (1 to 256), and
each face of its mesh names one slot by index, as in Blender. A new object has
one slot and every face uses slot 0. Projects saved before slots existed load
unchanged: each object keeps its one material and every face is in slot 0. The
face indices live in the mesh (`MeshAttributes::material_indices`, left out of
the file while every face is in slot 0); the slot list lives on the object.

In the inspector's **Material** page the slot list sits at the top. Each row
shows the material's swatch, its name, how many faces use the slot and how many
objects use the material. The buttons below it add a slot with a new material,
remove the active slot and move it up or down. Everything else on the page, the
color picker, the image textures and the dock's **Nodes** and **Code** tabs edit
the active slot's material. In Edit mode on a mesh, **Assign** moves the
selected faces to the active slot and **Select** adds the slot's faces to the
selection.

The rules follow Blender:

- **Remove** moves the removed slot's faces to the slot above it (slot 0's
  faces stay in slot 0). An object always keeps one slot.
- **Move** renumbers the faces, so every face keeps its material.
- **Linked duplicates.** The slot list's length and order belong to the mesh:
  adding, removing or moving a slot changes every object that shares the mesh.
  The material in a slot belongs to the object, so linked duplicates can show
  different materials in the same slot.
- **Join** merges slots by material: faces of a joined object move to the
  target's slot that holds the same material, and materials the target lacks
  become new slots. **Separate** keeps the slots.
- A face whose index is past the last slot draws with the last slot.

Edit tools keep each face's slot: faces made by extrude, inset, loop cut,
knife, bevel, subdivide and triangulate take the slot of the face they came
from, merge and delete keep the remaining faces' slots, and dissolving faces of
one slot gives one face in that slot. Modifiers do the same: subdivision,
mirror, array, solidify, bevel, weld, triangulate, wireframe, decimate,
displace and smooth carry the indices through. Remesh builds a new surface
with every face in slot 0. Boolean (the tool and the modifier) keeps each
operand's slot numbers, like Blender's Index Based material mode: a cutter
face in slot 1 lands in the target's slot 1.

Geometry nodes carry the indices through every node. The **Set material** node
(`set_material`) moves the selected faces of its geometry to the slot that
holds its material on the object being modified; setting the material through
`solid nodes` or the WebMCP `add_node` and `set_node` tools adds a slot for it
when the object has none. Object info and Join geometry keep the indices as
numbers. The node editor does not yet have a material picker for Set material.

Solid shading shows each face's slot base color, and Material Preview,
Rendered and `solid render` shade each face with its slot's material,
including custom WGSL and node graph materials (they run only on their slot's
faces). The sculpt live mesh keeps per-face colors while sculpting.

glTF import makes one object per mesh with one slot per primitive material,
and export writes one primitive per slot the faces use (see
[CLI: glTF](CLI.md#gltf)). OBJ import turns each `usemtl` group into a slot;
from a file, the `.mtl` libraries beside it set `Kd`, `Ks`, `Ns` and `d` as
OpenPBR fields, as Blender's importer maps them. OBJ export writes a `usemtl`
line per run of faces. STL and STEP carry no materials. The Blender bridge
(`solid blender`) gives each Blender object one material slot per Supersolid
slot and each triangle its slot's material index.

Scripts use the slot ops `add_material_slot`, `remove_material_slot`,
`move_material_slot`, `set_slot_material`, `assign_material_slot` and
`select_material_slot`, and `material` with `slot` edits a slot's material.
See `solid slot` in [CLI.md](CLI.md#material-slots) and the tools in
[WEBMCP.md](WEBMCP.md).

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
  the LTC microfiber sheen of Zeltner, Burley and Chiang 2022, the OpenPBR
  reference model and Cycles' default sheen, layered by its albedo.
- The coat absorbs along the refracted path, darkens the base by internal
  reflection (`coat_darkening`) and roughens the base as OpenPBR prescribes.
- Thin film uses Belcour and Barla 2017 on the dielectric and metal Fresnel,
  with polarized phases and three interference orders as in Cycles; a film
  of zero thickness leaves the Fresnel unchanged.
- Dispersion: when a path first meets a dispersive surface it picks one
  wavelength between 380 and 720 nm and carries it from then on, with the IOR
  from a Cauchy fit through `specular_ior` at 587.6 nm and an Abbe number of
  `transmission_dispersion_abbe_number / transmission_dispersion_scale`.
  Individual samples may be negative in RGB; only their average is
  meaningful.
- Subsurface is a random walk inside the mesh, like Cycles' random walk, with
  per-channel scattering distances `subsurface_radius *
  subsurface_radius_scale` turned into medium coefficients as in Chiang,
  Kutz and Burley 2016. Paths enter through a GGX refraction at the specular
  roughness, as in Cycles, and leave through a diffuse exit. It needs a
  closed mesh.
- A transmissive material with `transmission_depth` above zero fills its
  interior with a homogeneous medium: `transmission_color` is the color after
  that depth, and `transmission_scatter` adds scattering with a
  Henyey-Greenstein phase function. Inside a medium lights are sampled at
  equi-angular and free-flight distances combined by MIS, and shadow rays
  carry the medium's transmittance. Media do not nest.
- `geometry_thin_walled` treats the surface as a thin slab: transmission
  continues without refraction and subsurface becomes diffuse transmission.
  A smooth transmissive thin wall (a soap bubble) is crossed straight through
  by paths and shadow rays, so it casts a tinted shadow.

Energy conservation is measured with white furnace tests
(`crates/supersolid-render/tests/furnace.rs`): a white sphere in a uniform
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
The filename and dimensions appear on the slot. Images are embedded in `.supersolid`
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
for transmission. There is no displacement or alpha-cutout yet.

**Box**, **Sphere**, and **Plane XZ** generate coordinates from the mesh's local
bounding box, so moving/rotating an object does not slide the texture. Tile U/V
and offset U/V affect every slot and the custom shader's `input.uv`. Sphere mapping
is equirectangular. Generated box mapping has seams at projection boundaries.

**UV** reads the mesh's active UV map, as the UV editor lays it out, per face
corner, so seams fall where the map puts them. Tile and offset apply on top.
The same coordinates reach the node editor's Texture coordinate `uv` output
and a custom shader's `input.uv`. A mesh without a UV map falls back to Box.
While the UV editor's checker is on, Material Preview paints the selected mesh
(every mesh with a UV map, when nothing is selected) with an 8 x 8 checker in
its UV space, so stretching and seams show on the model. The checker never
reaches Rendered or exports.
Imported OBJ texture coordinates are not retained.

Images are limited to PNG/JPEG, 32 MiB compressed, 8192 pixels per dimension and
four megapixels per image. A scene may contain 64 MiB of decoded RGBA texture
references. Projects use base64 for image bytes; history shares immutable pixels
and counts them conservatively toward its memory budget.

## The bottom dock

The dock sits under the viewport: a 32 px tab strip and a panel you can drag
taller or shorter (double-click its top edge to reset). ⌘J / Ctrl+J shows or
hides the panel, ⌘⌥1 / Ctrl+Alt+1 opens **Nodes** and ⌘⌥2 / Ctrl+Alt+2
opens **Code**. The split button at the right of the strip shows a second tab
beside the active one. Both tabs edit the material in the selected object's
active slot (see [Material slots](#material-slots)); the command palette lists
them as **Node editor** and **Shader code**.

## Node graphs

A material may carry an optional graph (`Material::graph`, saved in projects
and absent from older ones). **Convert material to nodes** builds a graph that
renders the same surface: an OpenPBR Surface node wired to the Material output,
plus an Image texture node for each image slot in use.

Unlinked OpenPBR Surface inputs are the material's own fields, so the node, the
inspector and presets show and edit the same values. Only linked inputs reach
the generated code. Edits regenerate the material's WGSL 300 ms after they
settle, so dragging a value does not recompile on every frame; each edit (a
drag, a connection, a deletion) is one undo step.

Working on the canvas:

| Action | How |
| --- | --- |
| Add a node | Shift+A, right click, double-click empty canvas, or start typing a name |
| Connect | Drag from an output to an input (or the reverse); incompatible sockets refuse |
| Re-route or disconnect | Drag a linked input to another input, or drop it on empty canvas |
| New node for a link | Drop a dragged link on empty canvas: search opens and connects the new node |
| Edit a number | Drag it to scrub (Shift for fine steps, Ctrl to round), click to type a value or arithmetic |
| Edit a color | Click the swatch for an HSV picker (linear values shown) |
| Select | Click, Shift+click to extend, drag on empty canvas to box select, ⌘A for all |
| Move | Drag a header; hold Ctrl to snap to the 20-unit grid |
| Duplicate / delete | ⌘D or Shift+D / X, Delete or Backspace |
| Collapse | Click the chevron, double-click the header, or H |
| Pan / zoom | Scroll or middle drag / pinch, mouse wheel or ⌘ scroll (25 to 200%) |
| Frame all | Home or the frame button |

Socket colors give the type: gray float, yellow color, blue vector, green
shader. Floats, colors and vectors convert into each other (a float fills all
three components, a color becomes its luminance and a vector the mean of its
components). Shader
sockets connect only to shader sockets. Graphs hold at most 128 nodes and 384
links; connections that would make a cycle are refused.

Nodes, by category:

| Node | Inputs | Outputs and settings |
| --- | --- | --- |
| Texture coordinate (Input) | | Generated, UV, Object, Position, Normal, Reflection |
| Value, RGB (Input) | constant | Value / Color |
| Fresnel (Input) | IOR, Normal | Fac (dielectric Fresnel) |
| Layer weight (Input) | Blend, Normal | Fresnel, Facing |
| Noise texture (Texture) | Vector, Scale, Detail, Roughness, Distortion | Fac, Color (fractal Perlin) |
| Voronoi texture (Texture) | Vector, Scale, Randomness | Distance, Color, Position; F1, F2 or distance to edge |
| Wave texture (Texture) | Vector, Scale, Distortion, Detail, Detail scale, Detail roughness, Phase | Color, Fac; bands or rings, X/Y/Z/diagonal, sine/saw/triangle |
| Checker texture (Texture) | Vector, Color 1, Color 2, Scale | Color, Fac |
| Gradient texture (Texture) | Vector | Color, Fac; linear, quadratic, easing, diagonal, spherical, quadratic sphere, radial |
| Brick texture (Texture) | Vector, colors, Mortar, Scale, Mortar size/smooth, Bias, Brick width, Row height, Offset | Color, Fac |
| Ridged noise (Texture) | Vector, Scale, Detail, Dimension, Lacunarity, Offset, Gain | Fac (Musgrave ridged multifractal) |
| Image texture (Texture) | Vector (UV) | Color, Alpha; one of the material's five image slots |
| Color ramp (Color) | Fac | Color, Alpha; up to 16 stops, linear, ease or constant |
| Mix color (Color) | Fac, A, B | Result; 18 blend modes from Mix to Value, optional clamp |
| Separate color, Combine color (Color) | Color or channels | RGB or HSV channels |
| Mapping (Vector) | Vector, Location, Rotation °, Scale | Vector; point, texture, vector or normal |
| Vector math (Vector) | Vector, Vector, Scale | Vector, Value; 20 operations |
| Separate XYZ, Combine XYZ (Vector) | | components |
| Bump (Vector) | Strength, Distance, Height, Normal | Normal; optional invert |
| Normal map (Vector) | Strength, Color | Normal (tangent space, OpenGL +Y) |
| Math (Converter) | up to three values | Value; 30 operations, optional clamp |
| Map range (Converter) | Value, From min/max, To min/max, Steps | Result; linear, stepped, smoothstep |
| OpenPBR Surface (Shader) | every OpenPBR 1.1 input, grouped Base, Specular, Transmission, Subsurface, Coat, Fuzz, Thin film, Emission, Geometry | Surface |
| Material output (Output) | Surface | |

There is no ambient occlusion node: the path tracer already computes
occlusion from the scene, and a per-point estimate inside a surface function
would need extra rays the custom-code path does not have. Bump evaluates its
height input three times (at the point and one small step along the tangent
and bitangent), so a large graph behind a Bump costs up to three times as much.

Node previews are rendered on the CPU by `shader_graph::eval`, which mirrors
the WGSL library. They show each node's first linked output (or its color
output) over UV 0 to 1; the OpenPBR Surface preview is a lit sphere. They are
close to, not identical with, what the GPU renders: image textures are
sampled without filtering and the sphere's lighting is a fixed approximation.

The toolbar shows the graph's state: **Up to date**, **Updating…** while an
edit waits to compile, a count of issues (such as an unconnected Material
output), or **Graph error** when generation fails, in which case the material
keeps its last good code.

## Shader code

The **Code** tab edits the selected material's WGSL surface body.

- Every edit is checked in the background 300 ms after typing stops: the body
  is wrapped in the real surface function, with the library and parameter
  prelude, then parsed and validated with naga. Problems are listed at the
  right with their line and column (click one to jump to it), underlined in
  the code and marked in the gutter.
- With **Live** on (the default) code that checks clean is applied at once.
  Applies within two seconds of each other share one undo step. Undo, Detach
  or a graph edit made after the code was typed stands: the code then waits for
  **Apply** or the next edit. Turn Live off to apply only with **Apply**
  (⌘Return / Ctrl+Return).
- Applying still compiles the full Preview and Rendered pipelines on a
  background executor before the material changes. A failed compile keeps
  the applied material and history unchanged and shows the compiler output.
- **Presets** replaces the text with a starting point (one local undo step):
  the template, Marble, Wood, Brushed metal, Carbon fibre, Toon, Hologram and
  Procedural tiles. Applying one resets stored parameter values; choosing the
  applied one again resets them at once.
- ⌘Z / Ctrl+Z inside the editor undoes typing; outside it, document history.
  Tab and Shift+Tab indent and outdent the selected lines, ⌘/ toggles their
  comments, and Escape returns to the viewport. Unapplied text is kept per
  material until you open another project; only applied code is saved.
- When the code came from a node graph a banner says so. Applying edited code
  replaces the graph (undo brings it back); applying the generated code
  unchanged keeps it.

The legacy native Metal renderer takes Metal code: the tab works the same,
but background checks and Live apply are WGSL only, so Metal code is checked
when you apply.

### Parameters

A comment of the form `// @ui <kind> <name> [min..max] [= default]` declares
a parameter. It becomes a WGSL `let` of that name before your code, and a
slider, switch or color swatch above the editor:

```wgsl
// @ui float scale 1..20 = 8
// @ui int steps 1..8 = 4
// @ui bool invert = false
// @ui color tint = 0.85, 0.55, 0.2
```

Kinds are `float`, `int` (`i32` in code), `bool` and `color` (`vec3<f32>`,
linear). Values are stored per material in `Material::custom_params` and
reach the GPU in a 16-float parameter block (`input.params`), so moving a
slider re-renders without recompiling. Parameters past the 16 floats keep
their default as a constant. Malformed annotations are reported as warnings
in Problems.

## Custom shader contract

Enter a **function body** in the language shown by the editor. Supersolid supplies the
function signature and WGSL return statement. Texture slots are sampled
first. `surface` contains the resulting values and `input` provides coordinates.
The source runs at each shaded intersection, including secondary rays and sampled
emitters in Rendered mode. This is a surface-parameter shader, not a replacement
for the path tracer or its BSDF sampling/PDF implementation.

| Value | Type / meaning |
| --- | --- |
| `input.uv` | `float2`, the material's mapping (Box, Sphere, Plane XZ or the mesh UV map) after tiling and offset |
| `input.generated` | `float3`, local bounding-box coordinates, usually 0–1 |
| `input.position` | `float3`, world position |
| `input.normal` | `float3`, normal after image normal mapping |
| `input.view_direction` | `float3`, direction toward the incident ray origin |
| `input.time` | WGSL `f32`, seconds (`RenderSettings::shader_time`) |
| `input.frame` | WGSL `u32`, frame number (`RenderSettings::shader_frame`) |
| `input.object_id` | WGSL `u32`, index of the shaded object instance |
| `input.material` | WGSL `u32`, index of the material in the frame's material table |
| `input.ray_depth` | WGSL `u32`, 0 for camera rays, then one per bounce |
| `input.random` | WGSL `f32`, 0 to 1, different per point, sample and bounce |
| `input.footprint` | WGSL `f32`, the ray's footprint at the point, as texture filtering uses it to pick a mip level |
| `input.smooth_normal` | WGSL `vec3<f32>`, interpolated normal before normal mapping |
| `input.tangent`, `input.bitangent` | WGSL `vec3<f32>`, UV-aligned shading frame |
| `input.generated_dt`, `input.generated_db` | WGSL `vec3<f32>`, change of `generated` per unit along the tangent and bitangent |
| `input.uv_dt`, `input.uv_db` | WGSL `vec2<f32>`, the same for `uv` |
| `input.params` | WGSL `array<vec4<f32>, 4>`, the `@ui` parameter block |
| `surface.color` | `float3`, linear base color or glass tint, 0–1 |
| `surface.emission` | `float3`, linear emitted radiance, 0–1,000,000 |
| `surface.roughness` | `float`, bounded to 0.025–1 in the renderer |
| `surface.metallic` | `float`, 0–1 |
| `surface.ior` | `float`, 1.01–3 |
| `surface.normal` | `float3`, normalized and checked against the visible hemisphere |
| `surface.glass` | `bool`, choose the glass BSDF instead of PBR |

In WGSL, `surface` also carries every OpenPBR field under its material name
(for example `surface.coat_weight`, `surface.fuzz_color`,
`surface.specular_roughness_anisotropy` or `surface.transmission_depth`), with
`surface.thin_walled` for `geometry_thin_walled`, `surface.opacity` for
`geometry_opacity` and `surface.tangent` for the anisotropy direction. Values a
custom body writes are clamped to their valid ranges. Metal custom code has
only the `surface` fields in the table and the first five `input` rows.

`input.time` and `input.frame` stay 0 until something sets
`RenderSettings::shader_time` and `shader_frame`; the app does not animate
them yet. `input.object_id` and `input.random` give per-object variation and
dithering (for example `ss_random(input.object_id)`).

### Library

WGSL custom code and generated graphs share one library of `ss_` functions,
included with every custom surface (`supersolid_core::shader_code::WGSL_LIBRARY`):

| Function | Returns |
| --- | --- |
| `ss_hash1(x)`, `ss_hash2(p)`, `ss_hash3(p)`, `ss_hash33(p)` | stable 0 to 1 hashes of a coordinate's integer cell |
| `ss_random(seed: u32)` | 0 to 1 random value for an integer seed |
| `ss_perlin(p)` | signed Perlin gradient noise, about -1 to 1 |
| `ss_fbm(p, detail, roughness, lacunarity)` | fractal Perlin noise, 0 to 1 |
| `ss_noise(p, scale, detail, roughness, distortion)` | the Noise node, 0 to 1 |
| `ss_noise_color(p, scale, detail, roughness, distortion)` | three decorrelated noise channels |
| `ss_ridged(p, scale, detail, dimension, lacunarity, offset, gain)` | ridged multifractal |
| `ss_voronoi(p, scale, randomness, second)` | `SsVoronoi` (distance, color, position) |
| `ss_voronoi_edge(p, scale, randomness)` | distance to the nearest cell boundary |
| `ss_wave(p, kind, direction, profile, scale, distortion, detail, detail_scale, detail_roughness, phase)` | bands or rings, 0 to 1 |
| `ss_checker(p, scale)` | 1 on the first color's squares |
| `ss_gradient(p, kind)` | the Gradient node's seven kinds |
| `ss_brick(p, scale, mortar_size, mortar_smooth, bias, brick_width, row_height, offset)` | `vec2(tint, mortar)` |
| `ss_luminance`, `ss_srgb_to_linear`, `ss_linear_to_srgb`, `ss_rgb_to_hsv`, `ss_hsv_to_rgb` | color utilities |
| `ss_blend(mode, fac, a, b)` | the Mix node's 18 blend modes |
| `ss_rotate_euler(v, degrees)`, `ss_rotate_euler_inverse(v, degrees)` | XYZ Euler rotation |
| `ss_fresnel_dielectric(cosine, eta)` | dielectric reflectance |
| `ss_triplanar_weights`, `ss_triplanar_fbm`, `ss_triplanar_image` | tri-planar projection of noise or an image slot |
| `ss_bump(normal, tangent, bitangent, h, h_t, h_b, ...)` | normal perturbed by a height field |
| `ss_normal_map(normal, tangent, bitangent, color, strength)` | tangent-space normal map |
| `ss_image(input, slot, uv)` | a material image slot (0 to 4), filtered |
| `ss_map_range`, `ss_smoothstep`, `ss_smootherstep`, `ss_safe_divide`, `ss_safe_mod`, `ss_wrap`, `ss_snap`, `ss_pingpong`, `ss_smooth_min` | scalar math |

The comments in `crates/supersolid-core/src/shader_library.wgsl` give each
function's exact parameters and ranges. Names starting with `ss_` are
reserved.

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

Only applied code is saved; unapplied text in the Code tab lasts until the
app quits.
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

Run `cargo test --locked -p supersolid-core` for persistence and validation
tests, including node graph validation, code generation (checked with naga)
and CPU evaluation in `shader_graph::tests`, and
`cargo test --locked -p supersolid-render --lib` for CPU mip/source/geometry tests.
`cargo test --locked -p supersolid-render` runs actual GPU texture, glass, custom
compilation, fallback and recovery regressions on the selected backend, plus
the furnace and light-unit tests on wgpu. Add `-- --nocapture` to
`--test furnace` to print the measured table. `cargo run --release -p
supersolid-render --bin material-gallery -- <dir> 512` renders every preset
in Rendered and Material Preview for visual review. Use
`SUPERSOLID_RENDERER` to choose a backend. Shader translation tests generate SPIR-V,
MSL and HLSL on any host. Native Metal output still requires a Mac; cross-target
Rust checks do not compile native Metal source.
