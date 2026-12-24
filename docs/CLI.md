# `solid`: the headless CLI

`solid` (crate `crates/supersolid-cli`) edits, inspects, renders and
exports `.supersolid` scenes without opening the app. It is built for scripts
and AI agents: every command has a `--json` mode, errors are specific and
exit non-zero, and multi-step edits run as transactions. It depends on
`supersolid-core`, `supersolid-cad` and `supersolid-render` only.

```sh
cargo install --path crates/supersolid-cli      # or: cargo run -p supersolid-cli -- <args>
solid new scene.supersolid --template studio
solid add scene.supersolid sphere --name Ball --at 0,0.6,0 --size 1.2 --preset gold
solid render scene.supersolid -o scene.png --samples 256
```

The agent skill in `skills/supersolid/` is the task-oriented guide; its
`references/cli.md` lists every flag. This page covers the design, the
op vocabulary and the Blender bridge.

## Commands

| Command | Does |
| --- | --- |
| `new <file> [--template empty\|studio]` | Create a scene |
| `info <file>` | Objects, hierarchy, materials, lights, cameras, bounds, stats |
| `add <file> <kind> [--name --at --rotate --scale --size --look-at --parent --light --preset] [k=v...]` | Add `cube sphere cylinder torus plane cone part-box part-cylinder part-sphere light camera empty` |
| `set <file> <target> k=v...` | Set dotted fields on an object or on `@scene` |
| `remove`, `duplicate`, `rename`, `parent` | Hierarchy and object edits |
| `material <file> <obj> [--slot N] [--preset] [--single-user] [k=v...]` | Presets and material fields of slot 0 or slot N |
| `slot list\|add\|remove\|move\|set\|assign\|select <file> <obj> ...` | Material slots and the faces that use them (see [Material slots](#material-slots)) |
| `presets` | List material presets |
| `view <file> [--from --to --yaw --pitch --fov --ortho --frame]` | Move the view camera |
| `import <file> <obj\|stl\|step\|gltf\|glb>` | Add geometry, or a whole glTF scene, from a file |
| `export <file> <out.3mf\|.stl\|.step\|.obj\|.glb\|.gltf> [--selected a,b]` | Write visible geometry, or the visible scene as glTF. 3MF is for slicers: millimetres, Z up, with names and colours |
| `render <file> -o out.png [--width --height --samples --time-limit --mode --camera --world --indirect-clamp --view-transform --noise-threshold --backend --denoise]` | Render a PNG and report timing |
| `render <file> -o out/frame_####.png --frames 1-120 [--mp4 out.mp4]` | Render an animation as a PNG sequence (and an MP4); `--frame N` renders one frame |
| `key insert\|delete\|interpolation\|frame\|range\|list <file> ...` | Keyframes, the playhead and the playback range |
| `nodes modifier\|add\|link\|unlink\|set\|remove\|expose\|input\|show\|kinds ...` | Geometry nodes: add the modifier, edit its graph, set exposed inputs, inspect (see [Geometry nodes](#geometry-nodes)) |
| `exec <file> <script.json\|-> [--dry-run]` | Apply a JSON batch as one transaction |
| `blender <file> -o scene.py [--render-out --samples --width --height --camera --world --indirect-clamp --post]` | Write a Blender 5 script for a Cycles reference |
| `schema [topic]` | JSON schemas of ops and settable fields |

Exit codes: 0 success, 1 failure, 2 usage. With `--json`, failures print
`{"ok": false, "error": ...}` on stdout (plus `op_index` and `saved` for `exec`).

## How edits work

The op vocabulary lives in `supersolid-core` (`src/ops.rs`): serde types
for `add`, `set`, `remove`, `duplicate`, `rename`, `parent`, `material`,
`view`, the material slot ops (see [Material slots](#material-slots)) and
the animation ops `insert_keyframe`, `delete_keyframe`,
`set_frame`, `set_frame_range` and `set_interpolation` (see
[Animation](#animation)) and the geometry node ops (see
[Geometry nodes](#geometry-nodes)), with `apply(scene, op)` and
`apply_batch`. Both the CLI and the
planned WebMCP tools use it. `apply` works on a copy and swaps it in only if
the op succeeded and `Scene::validate` passes, so a failed op never leaves a
half-edited scene.

`set` is generic. For each section (`transform`, `material`, `light`,
`camera`, `empty`, `part`, and on `@scene` `world`, `render`, `view`) it
serializes the current value to JSON, writes the dotted path, deserializes
it back into the Rust type and runs the scene validators. A key that does
not round-trip is rejected with the list of known fields. New fields added
to `Material` or `Light` therefore work in `set`, `schema` and the Blender
bridge with no CLI change.

Parts are regenerated in-process through `supersolid_cad::worker::handle`
(the same handler the app's worker process runs), so `info`, `render`,
`export` and `blender` always see current tessellations.

`solid schema` output is generated with `schemars` (behind core's optional
`schema` feature) and by probing each settable type's serde form.

## Rendering

`solid render` drives `supersolid_render::Renderer` exactly as the app's
Rendered, Material Preview, Solid and Wireframe modes do, accumulating
samples until the target (or `--time-limit SECONDS` of sampling) and
writing a PNG (`--denoise` uses Open Image Denoise). It reports wall time,
setup time and GPU milliseconds per sample: `gpu_ms_per_sample` is wall time
of the sampling loop, and `kernel_ms_per_sample` the sampling passes alone
from GPU timestamps, where the adapter has them. Rendered submits up to 32
samples at once (about a second of work), with one readback each, so the
loop is not limited by round trips; images match one sample per submission.
`traversal` names the wgpu ray traversal: `hardware` ray queries where the
GPU has them, else the eight-wide BVH `wide`; `SUPERSOLID_TRAVERSAL=binary`
(or `wide`, `hardware`) overrides it for comparisons.

The scene renders as saved. Rendered mode lights it from light objects
(next-event estimation, invisible to camera rays, visible to reflections),
emissive meshes and the world. Lights use Blender's units: point, spot and
area `energy` is watts, sun `energy` is W/m². Point and spot lights are
spheres of `radius`; spots add `spot_angle` (full cone) and `spot_blend`;
area lights are `shape` rectangle or disk, `width` by `height` along local
X and Z, scaled by the object, emitting along local -Y; suns have
`sun_angle`, their angular diameter.

`--world` picks the light from outside the scene, for both `render` and
`blender`:

| `--world` | Light |
| --- | --- |
| `constant` (default for rendered) | the scene's `world.color` × `world.strength` |
| `studio` (default for preview), `courtyard`, `sunset` | Supersolid's procedural environments, importance sampled and seen by the camera |
| `hdri:PATH` or `PATH.hdr` | a Radiance HDR panorama |

`--world-rotation DEG` turns an environment about +Y and `--world-strength`
scales it. `.supersolid` files have no saved environment setting yet, so
scripts pass these flags (the render shots keep them in
`docs/shots/shots.json`). `--indirect-clamp` (default 10, 0 to disable)
limits each sample's light that bounced at least once, as Cycles' Clamp
Indirect.

`--camera NAME` renders through a camera object by converting it to the
view camera: focal length and sensor width give the field of view (sensor
fit to the image's larger side, as Blender's Auto fit), orthographic scale,
clipping. The view camera has no roll, so roll is reported and ignored.

## Material slots

Each mesh or part object has an ordered list of material slots and each
face uses one of them (see [Material slots](MATERIALS.md#material-slots)
for the rules). `solid slot` edits them, one op per command:

| Subcommand | Op | Does |
| --- | --- | --- |
| `slot list <file> <obj>` | (read) | Each slot's material and how many faces use it |
| `slot add <file> <obj> [--material NAME\|--preset P] [--name]` | `add_material_slot` | Add a slot after the last, with an existing material or a new one (default material without either) |
| `slot remove <file> <obj> <slot>` | `remove_material_slot` | Remove a slot; its faces fall back to the slot above |
| `slot move <file> <obj> <slot> <to>` | `move_material_slot` | Reorder; every face keeps its material |
| `slot set <file> <obj> <slot> [MATERIAL] [--preset P] [--name]` | `set_slot_material` | Put an existing material, or a new one from a preset, in a slot |
| `slot assign <file> <obj> <slot> --faces 0,3,4\|--all` | `assign_material_slot` | Move faces to a slot |
| `slot select <file> <obj> <slot>` | `select_material_slot` | Print the faces that use a slot (the WebMCP tool selects them in Edit mode) |

Slots count from 0. Adding, removing and moving a slot changes every object
that shares the mesh; `slot set` and `material --slot N` change only the
named object's slot, so linked duplicates can differ. `solid info` lists
each object's slot materials and, with more than one slot, the faces per
slot (`slot_faces` in `--json`). The ops work in `solid exec` batches with
the same fields:

```json
[
  {"op": "add_material_slot", "target": "Box", "preset": "gold", "name": "Trim"},
  {"op": "assign_material_slot", "target": "Box", "slot": 1, "faces": [3]},
  {"op": "material", "target": "Box", "slot": 1, "values": {"specular_roughness": 0.3}}
]
```

`solid render`, `solid export` and `solid blender` draw and write every
slot: glTF writes one primitive per used slot, OBJ writes `usemtl` runs, and
the Blender bridge gives each Blender object one material slot per
Supersolid slot and each triangle its slot's material index.

## Animation

A scene carries an `animation` block (`supersolid_core::animation`): a frame
rate, a playback range, the current frame, and one action per animated
object. An action holds F-curves, one per scalar channel, named by the same
dotted paths `set` uses: `transform.translation.x`, `transform.rotation.y`
(radians), `transform.scale.z`, `visible`, `material.base_color.r`,
`material.specular_roughness`, `light.energy`, `light.color.g`,
`camera.focal_length_mm`, and any other number in those sections. Scenes
without keys serialize exactly as before, and older files load unchanged.

Curves follow Blender's F-curve model, checked against samples exported from
Blender 5 (`animation/blender_fcurves.json`): constant, linear and Bezier
interpolation; the Penner easings (sine, quad, cubic, quart, quint, expo,
circ, back, bounce, elastic) with in, out and in-out; and auto clamped,
auto, vector, aligned and free handles with Blender's handle smoothing.
The presets `smooth`, `linear`, `constant`, `ease-in`, `ease-out`,
`ease-in-out`, `back`, `bounce` and `elastic` pick an interpolation and an
easing in one word.

Evaluation writes animated values into the scene at the current frame, so
`info`, `render`, `export` and `blender` all see the scene as it is at that
frame with no extra step. `set_frame` (or `solid key frame`) moves the
playhead and re-evaluates. An edit to an animated value holds until the
next frame change unless it is keyed; `set` says so in its output.
Evaluating 1000 animated objects (9 transform curves each) takes about
0.2 ms; `cargo bench -p supersolid-core --bench animation` measures it.

```sh
solid key range scene.supersolid --start 1 --end 48 --fps 24
solid key insert scene.supersolid Ball --frame 1 transform.translation=-1.5,0.5,0
solid key insert scene.supersolid Ball --frame 24 transform.translation=0,1.6,0 transform.rotation_deg=0,90,45
solid key insert scene.supersolid Ball --frame 48 transform.translation=1.5,0.5,0 --ease ease-in-out
solid key insert scene.supersolid Ball --frame 12 location        # key current values
solid key interpolation scene.supersolid Ball --frames 24 --ease bounce
solid key delete scene.supersolid Ball --frame 12
solid key list scene.supersolid
solid render scene.supersolid --frames 1-48 -o out/frame_####.png --mp4 out/ball.mp4
```

`key insert` takes paths (key the current values) and `path=value` pairs
(set, then key). Group paths expand to their components: `location`,
`rotation`, `scale`, `transform`, `material.base_color`. `rotation_deg`
takes degrees. Keying a rotation unwraps it toward the existing curve, so a
key never spins the long way round.

`render --frames A-B` (or `--frames scene` for the playback range) renders
each frame with one renderer, so the GPU starts once; `#`s in `-o` become
the zero-padded frame number, and without any, `_####` is added before the
extension. `--mp4` then runs ffmpeg (H.264, yuv420p, CRF 18, at the scene's
frame rate). Without ffmpeg on the PATH the PNGs are kept and a note says
so. `--frame N` renders one frame of the animation.

In `exec`, the animation ops are:

| Op | Fields |
| --- | --- |
| `insert_keyframe` | `target`, `frame` (default current), `paths` and/or `values` (`{"transform.translation": [0, 1, 0]}`), `ease`, `interpolation`, `easing`, `handles` |
| `delete_keyframe` | `target`, `frame` (default current) or `all: true`, `paths` |
| `set_frame` | `frame` |
| `set_frame_range` | `start`, `end`, `fps` (each optional) |
| `set_interpolation` | `target`, `paths`, `frames` (default every key), `ease`, `interpolation`, `easing`, `handles` |

`solid info --json` reports an `animation` block (range, fps, frame, key
frames and each animated object's channels) when the scene has keys.

## glTF

`solid import scene.supersolid model.glb` and `solid export scene.supersolid
out.glb` read and write glTF 2.0, binary `.glb` or JSON `.gltf` (export
embeds buffers and images as data URIs; import also reads `.bin` and image
files beside a `.gltf`, but never outside its folder). The code is
`supersolid-core/src/gltf/`, which works on bytes, so the app, the CLI and
the browser's `import_gltf` and `export_gltf` tools share it.

| glTF | Supersolid |
| --- | --- |
| Node hierarchy and TRS or matrix | Objects with parents and transforms |
| Mesh positions, normals, `TEXCOORD_0`, indices | One mesh object per node; each primitive material becomes a material slot and its faces use that slot. Export writes one primitive per slot the faces use |
| `pbrMetallicRoughness`, emissive and `KHR_materials_emissive_strength`, `_transmission`, `_ior`, `_volume`, `_clearcoat`, `_sheen`, `_specular`, `_iridescence` | OpenPBR material fields; textures become image texture nodes |
| Perspective and orthographic cameras | Cameras (vertical field of view, orthographic scale) |
| `KHR_lights_punctual` | Point, spot and sun lights, at 683 lm/W as Blender converts them |
| TRS animation, `LINEAR`, `STEP` and `CUBICSPLINE` | Keyframes; time 0 is frame 0, as in Blender |

Export writes evaluated meshes (modifiers applied), CAD parts as their
tessellation, the hierarchy, materials, cameras, lights and keyframe
animation. Area lights have no glTF type: they are written as hemisphere
spot lights with the same on-axis intensity, and the full light rides in
the light's `extras`, so a Supersolid round trip restores it. Curves glTF
cannot carry (Bezier handles, easing) are sampled once per frame.
Textures are placed by UV map in glTF, so imported materials use UV mapping,
and exporting a textured material with Box, Sphere or Plane XZ mapping says
that other apps will place its images differently. An unlit material becomes
emission of its base color and image.
Unsupported features never fail an import: skins, morph targets, occlusion
maps and compressed data (Draco, KTX2, WebP) are skipped, and the import
reports each skip as a note (`"notes"` with `--json`). So are animation
tracks that need more than 100,000 keys, nodes nested over 1,000 levels deep
and textures past the scene's 64 MiB. Imports with several
top-level objects report every new object in `"objects"`.

## Geometry nodes

`ModifierKind::Nodes` holds a geometry node graph
(`supersolid_core::geometry_nodes`), saved in the `.supersolid` file with the
rest of the modifier stack. `solid nodes` edits it one op per command;
each subcommand is a thin wrapper over an op in `src/ops/nodes.rs`, so the
same edits work in `solid exec` batches and through the WebMCP tools:

| Subcommand | Op | Does |
| --- | --- | --- |
| `nodes modifier <file> <obj> [--preset passthrough\|scatter] [--name]` | `add_geometry_nodes` | Add the modifier with a starter graph |
| `nodes add <file> <obj> <kind> [k=v...] [--name] [--at x,y]` | `add_node` | Add a node; `k=v` sets inputs and settings |
| `nodes link <file> <obj> FROM[:output] TO[:input]` | `link_nodes` | Link two sockets, picking the first fit when one is omitted |
| `nodes unlink <file> <obj> TO:input [--from NODE]` | `unlink_nodes` | Remove links into an input |
| `nodes set <file> <obj> <node> [k=v...] [--name] [--at x,y]` | `set_node` | Change inputs and settings, rename, move |
| `nodes remove <file> <obj> <node>` | `remove_node` | Remove a node and its links |
| `nodes expose <file> <obj> NODE:input [--name]` | `expose_input` | Make an input a field on the modifier |
| `nodes input <file> <obj> Name=value...` | `set_modifier_input` | Set exposed inputs by name |
| `nodes show <file> <obj>` | (read: `ops::node_graph`) | Exposed inputs, nodes, links, and the result or the failing node |
| `nodes kinds [kind]` | (read: `ops::node_kinds`) | Node types with settings, sockets and defaults |

The graph commands take `--modifier NAME` and otherwise use the object's
last Geometry Nodes modifier. Nodes are addressed by their unique name or
`#id`, sockets by snake_case name (`Scatter:points`). Every edit
re-evaluates the object and reports the result (`Result: 6724 vertices,
12801 faces`) or the evaluation error, which names the node
(`Node 'Scatter': This would scatter about 3200000 points, over the limit
of 1000000; lower the density`). A graph that fails to evaluate is still
saved, as a failing modifier is in the app: the object shows the mesh from
before the modifier until the graph is fixed. An edit that cannot be made
(an unknown node, a link between incompatible sockets, an Object info
pointing at its own object) fails and saves nothing. A Set material node
takes `material=NAME` (or `#id`) and moves its selected faces to the slot
holding that material; naming a material the object has no slot for adds
one, reported in the notes (`Added slot 1 for material Red`).

`solid nodes kinds` and `show` print values in their socket's type
(integers whole, booleans `true`/`false`); `--json` gives the same data as
the WebMCP `list_node_kinds` and `get_node_graph` tools. The agent guide
with every node type and a worked scatter example is
`skills/supersolid/references/geometry-nodes.md`.

## Blender bridge

`solid blender scene.supersolid -o scene.py` writes one self-contained Python
file (meshes embedded as zlib and base64) that rebuilds the scene in
Blender 5 and renders it with Cycles:

```sh
solid blender docs/scenes/v8-engine.supersolid -o scene.py
blender -b -P scene.py -- --out ref.png --samples 128
```

Script arguments after `--`: `--out PNG`, `--samples N`, `--width`,
`--height`, `--denoise/--no-denoise`, `--device auto|gpu|cpu`,
`--view-transform NAME`, `--view-exposure STOPS`,
`--show-lights/--no-show-lights`, `--blend FILE`, `--seed N`,
`--time-limit SECONDS`, `--keep-exr`. Without `--out` it only builds the
scene. It prints `SOLID_RESULT {...}` with the render time.

`--post FILE` embeds a Python file that runs after the scene is built and
before rendering, with `bpy` in scope, for node setups the bridge cannot
derive (`docs/shots/S06-post.py` rebuilds three custom WGSL surfaces as
Cycles nodes).

### What is exported

- **Meshes**: every visible mesh and part instance as world-space
  triangles, converted from +Y up to Blender's +Z up ((x, y, z) to
  (x, -z, y)). Shading uses custom split normals equal to the renderer's own
  per-corner normals: angle-weighted face normals within 45 degrees of the
  triangle's normal, computed in mesh space and transformed by the
  inverse-transpose. Degenerate triangles are dropped, as the renderer does.
  Mirrored transforms flip the winding.
- **Materials**: one Principled BSDF v2 per material (multiscatter GGX,
  random-walk subsurface), mapped from the typed OpenPBR material (table
  below), plus node setups where Principled has no input. Emissive
  materials sample both sides, matching Supersolid's two-sided emission.
- **Lights**: native Blender lights with the same units, `normalize` on,
  exposure 0. Point and spot: watts, `shadow_soft_size` = radius, soft
  falloff off; spot `spot_size` is the full cone and `spot_blend` carries
  over (both use Cycles' smoothstep edge). Area: watts, shape `SQUARE`,
  `RECTANGLE`, `DISK` or `ELLIPSE`, `size` = width and `size_y` = height,
  each times the object's scale on that axis, spread 180 degrees. Sun:
  `strength` in W/m², `angle` = `sun_angle`. Lights shine along local -Y in
  Supersolid and local -Z in Blender; the matrix converts, scale is folded
  into the area size.
- **Camera**: the view camera (`--camera view`, vertical sensor fit, lens
  from the vertical field of view) or a camera object (focal length, sensor
  width with Auto fit, orthographic scale, clipping).
- **World** (`--world`, as `solid render`): the constant colour and
  strength; a procedural environment evaluated by a NumPy port on the same
  512 × 256 texel grid Supersolid bakes, so the two are identical; or the
  HDRI loaded as is. Environments use linear interpolation, `--world-strength`
  and a Mapping node turning the lookup by minus the rotation about Z, which
  equals Supersolid's turn about +Y. The camera sees the environment, as in
  Rendered.
- **Cycles settings**: bounce limits `render.max_bounces - 1` (Cycles stops
  one scattering event later than its setting; Supersolid counts events), 32
  transparent bounces, Clamp Indirect = `--indirect-clamp`, no direct
  clamp, no glossy blur, caustics on, light threshold 0, box pixel filter
  1 px wide, adaptive sampling off, GPU when available (Metal, OptiX, CUDA,
  HIP or oneAPI).

### Material mapping

Classic names (`metallic`, `roughness`, `ior`, `emission`, the Glass
shader) are converted when a scene loads, so the bridge only sees OpenPBR
fields.

| OpenPBR | Cycles |
| --- | --- |
| `base_color` × `base_weight` | Base Color |
| `base_metalness` | Metallic (Glass: 0) |
| `base_diffuse_roughness` | Diffuse Roughness |
| `specular_roughness` | Roughness, at least 0.025 as the renderer clamps |
| `specular_roughness_anisotropy`, `geometry_tangent_rotation` | Anisotropic and Roughness solved so Cycles' alphas equal Supersolid's (`r² √(2 / (1 + (1-a)²))` along the tangent, `(1-a)` times that across); Anisotropic Rotation = rotation / 2π; a radial Z Tangent node, the direction Supersolid uses by default. Ratios beyond Cycles' range (a > 0.9) keep the tangent alpha, with a note. |
| `specular_ior`, `specular_weight` | IOR with F0 scaled by the weight, as Supersolid folds it in; Specular IOR Level 0.5 |
| `specular_color` | Specular Tint (F82 tint on metals, as both renderers use) |
| `transmission_weight` | Transmission Weight |
| `transmission_color`, depth 0 | Base Color = color², because Principled tints each crossing by √Base Color and Supersolid by the color |
| `transmission_color`, `transmission_depth` > 0 | Volume Absorption: Beer-Lambert density so the transmittance is the color at that depth |
| `transmission_scatter`, `transmission_scatter_anisotropy` | Volume Scatter, density scatter / depth, Henyey-Greenstein anisotropy |
| `transmission_dispersion_scale`, `_abbe_number` | three Glass BSDFs (multiscatter GGX), one per RGB channel at that channel's response-weighted mean IOR of Supersolid's Cauchy fit, mixed by transmission weight |
| `geometry_thin_walled` with transmission | Principled reflection plus a Transparent BSDF of `tint (1 - F) / (1 + F)` (a slab), with the Fresnel IOR kept on back faces |
| `subsurface_weight`, `_color`, `_radius`, `_radius_scale`, `_scatter_anisotropy` | Subsurface Weight, Base Color mixed toward the color, Scale, Radius, Anisotropy (Random Walk). Each Radius channel is 4π s(a) times its scale, s(a) = 1.9 − a + 3.5 (a − 0.8)², because Cycles divides the radius by 4π and Supersolid multiplies it by s(a) of the subsurface color |
| `coat_weight`, `_color`, `_roughness`, `_ior` | Coat Weight, Tint, Roughness, IOR |
| coat over the base | Roughness roughened `(r⁴ + 2 r_c⁴)^¼` by the coat weight, Base Color darkened by `(1 - k) / (1 - k albedo)` times `coat_darkening`, IOR replaced by the base-to-coat relative IOR, as OpenPBR and Supersolid do and Cycles' coat does not |
| `fuzz_weight`, `_color`, `_roughness` | Sheen Weight, Tint, Roughness (at least 0.05) |
| `thin_film_thickness` (µm), `thin_film_ior` | Thin Film Thickness (nm), Thin Film IOR |
| `thin_film_weight` below 1 | Mix Shader between the material with and without the film |
| `emission_luminance` × `emission_color` | Emission Color = e / max(e), Strength = max(e) |
| `geometry_opacity` | Alpha |

Not mapped, each reported as a note: coat anisotropy, image textures
(flat factors are used), custom shader code (its OpenPBR values are used;
see `--post`), thin-walled subsurface.

### View transform

By default (`--view-transform supersolid`) the script follows the scene's
`render.view_transform`. New scenes use AgX, which Blender's own AgX view
matches (mean error 0.30 of 255 over 3,598 test colours), and Standard maps
to Blender's Standard. Older scenes keep the ACES-style curve below.
`--view-transform agx`, `aces` or `standard` pins one of Supersolid's
transforms whatever the scene saves, as `solid render --view-transform`
does; any other value is passed to Blender as a view name.

The render shots pin `aces` for both renderers (`view_transform` in
`docs/shots/shots.json`). It is the one transform where both images go
through the same function: Cycles writes linear light and the script applies
Supersolid's curve to it, so a difference in the side-by-sides is a
difference in light, never in tone mapping. AgX through Blender's OCIO
lookup table is close but not identical, and the shot scenes save a mix of
AgX and ACES.

Supersolid's display transform is exposure, then
`x(2.51x + 0.03) / (x(2.43x + 0.59) + 0.14)` (Narkowicz's ACES fit,
without his 0.6 input scale), then the sRGB curve. No stock Blender view
matches it exactly, so by default (`--view-transform supersolid`) the script
renders a linear EXR, applies that exact curve in NumPy and writes the PNG
itself. The EXR is deleted unless `--keep-exr`.

For a `.blend` or a stock view, the closest is **ACES 1.3 with +1.05 stops**
(`--view-transform "ACES 1.3" --view-exposure 1.05`; saved `.blend` files
use it). Measured with Blender's own OpenColorIO config against the exact
curve, best exposure found by search, mean absolute error in display units
(0 to 1):

| Blender view | Best exposure | Grey ramp error | Saturated colours error | On the spheres render |
| --- | --- | --- | --- | --- |
| exact curve (default) | | 0 | 0 | 0.013 (sampling noise floor) |
| ACES 1.3 | +1.05 | 0.004 | 0.040 | 0.016 |
| Khronos PBR Neutral | +0.75 | 0.022 | 0.047 | 0.026 |
| ACES 2.0 | +1.35 | 0.029 | 0.056 | 0.034 |
| Standard | +0.20 | 0.040 | 0.044 | 0.056 |
| AgX | +0.55 | 0.046 | 0.063 | 0.046 |
| Filmic | +0.30 | 0.049 | 0.056 | 0.038 |

ACES 1.3 tracks grey closely but desaturates bright saturated colours more
than the fitted curve.

### Verification

`scripts/shots/render-shots.sh` renders the six procedural shots in
`docs/shots/` (built by `scripts/shots/build-shots.sh`) with both renderers
and writes side-by-sides and a colour check. Round 02, on an Apple M4 Pro
with Blender 5.0.1 at 1280 × 720, Supersolid at 1024 samples and Cycles at
4096:

| Shot | Supersolid | Cycles | Supersolid in Cycles' time | Whole-frame S, V (ours minus Cycles) |
| --- | --- | --- | --- | --- |
| S01 material lineup (14 presets) | 86.2 s (84 ms/spp) | 113.2 s (28 ms/spp) | 1322 spp | −0.2, −0.1 |
| S02 Cornell box | 82.6 s (81 ms/spp) | 162.8 s (40 ms/spp) | 1888 spp | +0.2, −0.6 |
| S03 V8, three-light rig, studio | 57.3 s (56 ms/spp) | 125.4 s (31 ms/spp) | 2318 spp | +0.2, −0.3 |
| S04 spot light through fog | 48.3 s (47 ms/spp) | 240.5 s (59 ms/spp) | 4528 spp | +1.8, −3.0 |
| S05 prism and glass ball, small sun | 32.7 s (32 ms/spp) | 85.0 s (21 ms/spp) | 2722 spp | +0.8, −1.0 |
| S06 custom WGSL and presets | 39.9 s (39 ms/spp) | 93.8 s (23 ms/spp) | 2452 spp | −0.1, +0.2 |

S and V are HSV saturation and value in percentage points. Cycles times
exclude its first-run kernel compile (about 70 s).

Round 95, after the render speed work, with both renderers through the
ACES curve (`"view_transform": "aces"` in `docs/shots/shots.json`):

| Shot | Supersolid | Cycles | Supersolid in Cycles' time | Whole-frame S, V | Largest cell gap in V |
| --- | --- | --- | --- | --- | --- |
| S01 material lineup | 54.2 s (53 ms/spp) | 106.3 s (26 ms/spp) | 1678 spp | +0.3, +0.3 | +2.2, the soap bubble |
| S02 Cornell box | 55.0 s (54 ms/spp) | 133.5 s (33 ms/spp) | 2486 spp | +0.2, −0.4 | −0.8 |
| S04 spot light through fog | 44.3 s (43 ms/spp) | 204.3 s (50 ms/spp) | 4946 spp | +0.2, −0.7 | −1.7, the beam |

Light sampling in media, transparent shadows through thin walls, the
microfiber sheen, the GGX subsurface entry, hit points rebuilt from
barycentrics and Cycles' scale for the indirect clamp closed the gaps
round 02 listed. Before the ACES pin, round 94 measured S03 at +0.2, −0.2,
S05 at +0.5, −0.8 and S06 at −0.1, 0.0, every cell within 2 points except
S05's caustic.

Bright, firefly-driven regions such as caustics read darker at fewer
samples because each pixel clips on screen: in round 94 S05's caustic was
0.21 (display-linear) at 1024 samples against Cycles' 0.47 at 4096, but
0.46 when Supersolid took Cycles' time (5500 samples). Compare caustics at
equal samples.

Differences that are the renderers, not the bridge, by visual impact:

1. **Lamp shape (S04).** The spot's cone hides its 0.3 m sphere from the
   camera, so both renderers show the lamp only through the fog inside
   it. Cycles' disc has one side cut straight, a D; Supersolid's is round.
   Not yet traced.
2. **Lights inside a refracting volume (S04).** Supersolid's BTDF carries
   radiance's 1/η² through a refraction and Cycles' does not, so light
   emitted inside a dielectric leaves it 1/η² dimmer than in Cycles: 2%
   for S04's fog, whose IOR is 1.01, most of that frame's −0.7.
3. **Speed.** Per sample Supersolid is about twice as slow as Cycles on
   S01, 1.6 times on S02 and 15% faster on S04. Subsurface walks are the
   largest share on S01: before the speed work, compiling them out took it
   from 94 to 66 ms per sample.

Thin walls differ through the bridge: Cycles has no thin-walled mode, so
the soap bubble is Principled's one-interface reflection F plus a
transparent (1 − F) / (1 + F) lobe. Supersolid's slab also reflects off
its far face, 2F / (1 + F) in all, so the bubble reads about 5 levels
brighter in sRGB, most at its rim.

S06's marble, checker and wood are node-for-node ports of their WGSL in
`docs/shots/S06-post.py`, and the marble matches vein for vein.

Partly metallic materials: Supersolid scales the diffuse lobe by (1 − F)
with the metal-tinted F0, so at `base_metalness` 0.5 it is about 5% darker
than Cycles' linear blend.
