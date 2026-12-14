# `mallow` command reference

`mallow [--json] <command> ...`. `--json` can go before or after the
command. Run `mallow <command> --help` for the same information.

## Output and exit codes

- Text mode prints readable lines, then `note: ...` lines for anything worth
  knowing (shared materials, skipped objects, unit assumptions).
- `--json` prints exactly one JSON object on stdout:
  - success: `{"ok": true, ...command fields, "notes": [...]}`
  - failure: `{"ok": false, "error": "..."}`, plus `op_index` and `op` when
    an `exec` step failed, or `"usage": true` for a bad command line.
- Exit codes: 0 success, 1 failure, 2 usage error.
- Commands that change a file load it, apply the change, regenerate parts,
  validate the scene and save atomically. On any error the file is untouched.

## Targets and values

- A target is an object's name, or its id as `12` or `#12`. Unknown names
  get a "did you mean" list. If several objects share a name (possible in
  files written elsewhere) you must use the id.
- `@scene` targets scene settings: `world.*`, `render.*`, `view.*`.
- `key=value`: the value is parsed as JSON when it can be (`0.5`, `true`,
  `[1,0.5,0]`), otherwise taken as text. Text forms: `#rrggbb` (sRGB,
  converted to linear), `x,y,z` for vectors, one number fills a vector.
- Keys are dotted paths. Vector components: `.x .y .z`, `.r .g .b` or
  `.0 .1 .2`. Example: `transform.translation.y=2`.

## Commands

### new
`mallow new <file> [--template empty|studio] [--force]`

Creates a scene. `studio` adds a dark plinth, an emissive key light panel, a
grey world and a framed view. Refuses to overwrite without `--force`.
JSON: `file`, `objects`.

### info
`mallow info <file>`

Objects (id, name, kind, parent, transform with `rotation_deg`, world
position, bounds, materials, mesh counts, part state, light or camera
data), hierarchy (with ids), materials with their users, lights, cameras,
scene bounds, view, world, render settings and stats. Parts that need it are
regenerated in memory first.

### add
`mallow add <file> <kind> [key=value...] [--name N] [--at x,y,z] [--rotate x,y,z] [--scale s|x,y,z] [--size s|x,y,z] [--look-at x,y,z] [--parent P] [--light point|spot|area|sun] [--preset NAME]`

Kinds: `cube sphere cylinder torus plane cone part-box part-cylinder
part-sphere light camera empty`.

- `--size` is the bounding size in metres. One number sets the largest
  dimension and keeps proportions; `x,y,z` sets each axis (a flat axis such
  as a plane's Y stays flat). Meshes bake the size into vertices. Parts
  turn it into their feature parameters (box: x,y,z; cylinder: diameter
  max(x,z), height y; sphere: diameter).
- `--rotate` is degrees, XYZ Euler.
- `--parent` keeps the world placement given by `--at`.
- Lights: point and spot default to 1000 W with radius 0.1 m, area to 500 W
  at 1 x 1 m, sun to 3 W/m² with `sun_angle` 0.526 degrees. `--size` sets
  a point or spot radius (half the size) or an area light's width (x) and
  height (z); a sun has no size. Set others with `light.*` values
  (`spot_angle`, `spot_blend`, `shape` rectangle or disk, `width`,
  `height`, `sun_angle`).
- Trailing `key=value` pairs are applied like `set`.
JSON: `outcome {op, id, name, changed, notes}`, `regenerated` for parts.

### set
`mallow set <file> <target> key=value...`

Sections on objects: `name`, `visible`, `selectable`, `transform.*`
(`transform.rotation` radians, `transform.rotation_deg` degrees),
`material.*` (the object's first material), `light.*`, `camera.*`,
`empty.display_size`, `part.*` (the part's feature history). On `@scene`:
`world.*`, `render.*`, `view.*`.

Every key is checked against the type: a typo fails with the list of known
fields, and values go through the scene's own validators (for example
roughness must be 0 to 1 and IOR 1.01 to 3). All pairs in one call apply
together or not at all. `mallow schema` lists every field.

### remove
`mallow remove <file> <target> [--children]`

Deletes the object. Its children move to the scene root keeping their
world placement, unless `--children` deletes them too. Mesh, material and
part data used by nothing else is removed with it.

### duplicate
`mallow duplicate <file> <target> [--name N] [--linked] [--at x,y,z]`

Copies one object (not its children) with its own mesh, material and part
data. `--linked` shares the mesh and material instead. Without `--at` the
copy is offset by (0.4, 0, 0.4) from the original.

### rename
`mallow rename <file> <target> <new-name>`

### parent
`mallow parent <file> <target> <parent> [--keep-local]` or
`mallow parent <file> <target> --clear`

Keeps the world placement by default; `--keep-local` keeps the local
transform instead. Parenting an object under its own descendant is refused.

### material
`mallow material <file> <target> [--slot N] [--preset NAME] [--single-user] [key=value...]`

Applies a preset, then the values, to the material in slot 0 (or slot
`--slot N`). Keys are material fields without the `material.` prefix.
`--single-user` copies a shared material first so other objects keep
theirs. `mallow presets` lists presets.

### slot
Material slots: each face of a mesh uses one of its object's slots,
counted from 0. All take `<file> <obj>` and `--json`.

- `mallow slot list <file> <obj>`: each slot's material and face count.
  JSON: `slots` (`slot`, `material`, `faces`).
- `mallow slot add <file> <obj> [--material NAME|--preset P] [--name N]`
  adds a slot after the last, with an existing material or a new one.
- `mallow slot remove <file> <obj> <slot>`: its faces move to the slot above.
- `mallow slot move <file> <obj> <slot> <to>`: faces keep their materials.
- `mallow slot set <file> <obj> <slot> [MATERIAL] [--preset P] [--name N]`
  puts another material in the slot, for this object only.
- `mallow slot assign <file> <obj> <slot> --faces 0,3,4|--all`
- `mallow slot select <file> <obj> <slot>` prints the slot's faces. JSON:
  `outcome.faces`.

Add, remove and move change every object that shares the mesh. Ops for
`exec`: `add_material_slot`, `remove_material_slot`, `move_material_slot`,
`set_slot_material`, `assign_material_slot`, `select_material_slot`
(`scripting.md`).

### view
`mallow view <file> [--from x,y,z] [--to x,y,z] [--yaw DEG] [--pitch DEG] [--fov DEG] [--ortho|--perspective] [--frame] [--objects A,B] [--aspect R]`

Moves the scene's view camera, which `render` and `blender` use by default.
`--frame` fits visible geometry (or `--objects`) for the given aspect
(default 16:9). Yaw and pitch orbit the target.

### import
`mallow import <file> <path> [--name N] [--unit mm|cm|m|in]`

`.obj` (each `usemtl` group becomes a material slot; `.mtl` files beside
it set colour, specular, roughness and opacity), `.stl` (binary or
ASCII; `--unit` gives the file's unit, default mm), `.step`/`.stp`
(becomes a part with a feature history) and `.gltf`/`.glb` (glTF 2.0: the
node hierarchy, meshes with one material slot per primitive material, PBR
materials and textures, cameras, lights and
transform animation; skipped features are listed as notes, and `--json`
lists every new object in `objects`).

### export
`mallow export <file> <out> [--selected A,B] [--unit mm|cm|m|in]`

The extension picks the format: `.obj` (world-space polygons, one `o` per
object, `usemtl` per run of faces in one slot, no .mtl), `.stl` (binary,
world space), `.step`/`.stp`, `.glb`
(binary glTF 2.0) or `.gltf` (JSON with embedded data).
Exports effectively visible objects, or only `--selected`. STEP contains
parts and closed-manifold meshes; open meshes are skipped with a note.
glTF keeps the hierarchy, materials (one primitive per used slot), cameras,
lights and keyframes; meshes
are written with modifiers applied, and area lights become hemisphere spot
lights with the original light kept in `extras`.

### render
`mallow render <file> -o out.png [--width 1280] [--height 720] [--samples N] [--time-limit SECONDS] [--mode rendered|preview|solid|wireframe] [--camera view|NAME] [--world constant|studio|courtyard|sunset|hdri:PATH] [--world-rotation DEG] [--world-strength S] [--indirect-clamp C] [--backend auto|wgpu|native-metal|metal|dx12|vulkan] [--denoise] [--exposure STOPS] [--bounces N] [--grid] [--edges]`

Renders through Meshmallow's renderer and prints timing.

- `rendered` path traces until `--samples` (default: the scene's
  `render.max_samples`) or `--time-limit` seconds of sampling. `preview`
  is one frame of Material Preview image-based lighting. `solid` and
  `wireframe` are the modelling views.
- Light objects light `rendered` mode natively and are invisible to the
  camera, as in Blender.
- `--world` (default `constant` for rendered, `studio` for preview):
  `constant` is the scene's world colour × strength; the built-in
  environments and `hdri:PATH` (Radiance .hdr) are importance sampled and
  seen by the camera. `--world-rotation` turns them about +Y.
- `--indirect-clamp` (default 10, 0 off) limits light that bounced at
  least once, per sample, as Cycles' Clamp Indirect.
- `--view-transform agx|aces|standard` (default: the scene's
  render.view_transform; new scenes use AgX, older files ACES).
- `--noise-threshold T` stops sampling once the image's noise is below T
  (default: the scene's render.noise_threshold, 0.03 for new scenes); 0
  always takes every sample, as the shot harness does.
- `--camera NAME` renders through a camera object: its focal length,
  sensor width (fit to the image's larger side), projection and clipping.
  Camera roll is not supported by the view camera and is reported.
- Native Metal (`--backend native-metal`) ignores light objects,
  environments and OpenPBR lobes, with a note; the default uses wgpu.
- `--frame N` renders the animation at frame N (default: the scene's
  current frame).
- `--frames A-B` renders a PNG sequence with one renderer. `--frames scene`
  uses the playback range; `--frames 24` one frame. `#`s in `-o` become the
  zero-padded frame number (`out/frame_####.png`); without any, `_####` is
  added before the extension. Folders are created.
- `--mp4 out.mp4` (with `--frames`) encodes the sequence as H.264 at the
  scene's frame rate. It needs `ffmpeg` on the PATH; without it the PNGs are
  kept and a note says so.
JSON: `render {output, width, height, mode, samples, seconds,
setup_seconds, gpu_ms_per_sample, kernel_ms_per_sample, backend, traversal,
device, camera, world, indirect_clamp, time_limit, denoised}`. With `--frames`: `sequence {start,
end, count, pattern, fps, seconds, files, render (the first frame's
report), mp4}`.

### key
Keyframes, the playhead and the playback range. Each subcommand runs one of
the `exec` keyframe ops and saves the file.

- `mallow key insert <file> <obj> [paths...] [path=value...] [--frame F] [--ease E] [--interpolation I] [--easing in|out|in-out|auto] [--handles H]`
  keys current values for paths (`location`, `rotation`, `scale`,
  `transform`, `visible`, `material.base_color`, `light.energy`,
  `camera.focal_length_mm`...) and sets then keys `path=value` pairs
  (`transform.translation=0,1,0`, `transform.rotation_deg=0,90,0`). With
  neither, location, rotation and scale are keyed. Default frame: current.
- `mallow key delete <file> <obj> [paths...] [--frame F | --all]`
- `mallow key interpolation <file> <obj> [paths...] [--frames 1,24] [--ease E] [--interpolation I] [--easing ...] [--handles H]`
  retimes existing keys (default: every key of the object).
- `mallow key frame <file> F` moves the playhead; animated values are
  evaluated there and saved.
- `mallow key range <file> [--start N] [--end N] [--fps F]`
- `mallow key list <file> [obj]` lists animated objects, channels and key
  frames.

`--ease`: `smooth linear constant ease-in ease-out ease-in-out back bounce
elastic`. `--interpolation`: `constant linear bezier sine quad cubic quart
quint expo circ back bounce elastic`. `--handles`: `auto-clamped auto vector
aligned free`.

### nodes
Geometry nodes: a modifier whose node graph builds or changes the mesh.
Guide, node types and a worked example: `geometry-nodes.md`. The graph
commands take `<file> <obj>` and `--modifier NAME` (default: the object's
last Geometry Nodes modifier); every edit reports the evaluated result or
the failing node in its notes.

- `mallow nodes modifier <file> <obj> [--preset passthrough|scatter] [--name N]`
  adds the modifier. `passthrough` links Group input to Group output;
  `scatter` scatters small ico spheres and exposes Density, Seed and Size.
- `mallow nodes add <file> <obj> <kind> [key=value...] [--name N] [--at x,y]`
  adds a node; `key=value` sets inputs (`radius=0.2`, `offset=[0,1,0]`)
  and settings (`operation=multiply`, `object=Rock`, `material=Gold` on
  `set_material`, which adds a slot for Gold when the object has none).
- `mallow nodes link <file> <obj> FROM[:output] TO[:input]`; a missing
  socket picks the first that fits.
- `mallow nodes unlink <file> <obj> TO:input [--from NODE]`
- `mallow nodes set <file> <obj> <node> [key=value...] [--name N] [--at x,y]`
- `mallow nodes remove <file> <obj> <node>`
- `mallow nodes expose <file> <obj> NODE:input [--name N]` makes the input a
  field on the modifier.
- `mallow nodes input <file> <obj> Name=value...` sets exposed inputs
  (clamped to their range).
- `mallow nodes show <file> <obj>` prints exposed inputs, nodes, links and
  the result or error. JSON: `file`, `graph` (`inputs`, `nodes`, `links`,
  `result` or `error`).
- `mallow nodes kinds [kind]` lists node types with settings, inputs
  (types, defaults, implicit fields) and outputs. JSON: `kinds`.

Nodes are addressed by name or `#id`, sockets by snake_case name.

### exec
`mallow exec <file> <script.json|-> [--dry-run]`

Applies a JSON batch as one transaction. See `scripting.md`.
JSON: `file`, `dry_run`, `saved`, `steps` (one per op), `outputs` (exports
and renders written after saving).

### blender
`mallow blender <file> -o scene.py [--render-out PNG] [--samples N] [--width 1280] [--height 720] [--camera view|NAME] [--world ...] [--world-rotation DEG] [--world-strength S] [--indirect-clamp C] [--post FILE.py] [--view-transform meshmallow|agx|aces|standard|NAME] [--denoise] [--device auto|gpu|cpu] [--show-lights]`

Writes a self-contained Blender 5 script. Run it with
`blender -b -P scene.py -- --out ref.png --samples 128`. Pass the same
`--camera`, `--world*` and `--indirect-clamp` as to `render` so both
renderers see the same scene. `--view-transform` follows the scene by
default (`meshmallow`); pass the same `agx`, `aces` or `standard` as to
`render` to pin one on both sides (`aces` applies Meshmallow's exact curve to
Cycles' linear output). `--post FILE.py` embeds Python that runs
after the scene is built (with `bpy` in scope), for node setups such as
custom-shader approximations. Script arguments after `--`: `--out`,
`--samples`, `--width`, `--height`, `--denoise/--no-denoise`, `--device`,
`--view-transform`, `--view-exposure STOPS`,
`--show-lights/--no-show-lights`, `--blend FILE` (also save a .blend),
`--seed`, `--time-limit SECONDS`, `--keep-exr`. Without `--out` the script
only builds the scene (useful with `--blend`). It prints a
`MALLOW_RESULT {json}` line with timing. Every OpenPBR field is mapped;
the table and caveats are in `docs/CLI.md`.

### schema
`mallow schema [all|ops|material|light|camera|transform|world|render|view|presets]`

JSON schemas generated from the code: the exec op schema, and for each
settable type its fields with type, default and enum values.

### presets
`mallow presets`: names and descriptions of material presets.
