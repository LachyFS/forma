---
name: meshmallow
description: Create, edit, inspect, render and export Meshmallow 3D scenes (.mallow files) headlessly with the `mallow` CLI. Use when asked to build or change a Meshmallow scene, add objects, lights or cameras, set materials, animate with keyframes, build procedural geometry with geometry nodes (scatter, instance, displace), render a PNG, an image sequence or an MP4, export OBJ/STL/STEP/glTF, import models (including glTF .glb/.gltf scenes), or produce a Blender/Cycles reference render of a Meshmallow scene.
---

# Meshmallow scenes with `mallow`

`mallow` edits `.mallow` scene files without the app. Every command takes
`--json` and prints one JSON object; failures exit non-zero (1 for errors, 2
for usage) and never leave a half-written file.

## When to use

- The user wants a Meshmallow scene created or changed: objects, materials,
  lights, cameras, world, view.
- The user wants a picture of a scene (`mallow render`) or a Cycles reference
  (`mallow blender`).
- The user wants geometry in or out: OBJ, STL, STEP, or whole scenes as glTF (.glb, .gltf).
- The user wants procedural geometry: scatter copies over a surface,
  instance meshes on points, displace with noise (`mallow nodes`).

Do not hand-edit `.mallow` JSON. The format has invariants (ids, shared data
blocks, part tessellations) that `mallow` validates on every save.

## Setup

```sh
cargo install --path crates/meshmallow-cli   # puts `mallow` on PATH
# or: cargo build -p meshmallow-cli && alias mallow=target/debug/mallow
mallow --help
```

## Quickstart

```sh
mallow new scene.mallow --template studio        # plinth, key light panel, world
mallow add scene.mallow sphere --name Ball --at 0,0.6,0 --size 1.2 --preset gold
mallow set scene.mallow Ball material.specular_roughness=0.15
mallow add scene.mallow light --light area --name Key --at -3,5,3 --look-at 0,0.5,0 light.energy=1500
mallow view scene.mallow --frame
mallow render scene.mallow -o out.png --samples 256
mallow info scene.mallow --json
```

Look at the PNG after rendering (open it with your image viewing tool). Do
not assume a render looks right.

## The safe way to edit: `exec`

For more than one change, write a JSON batch and apply it as one
transaction. Validate it first with `--dry-run`:

```sh
mallow exec scene.mallow ops.json --dry-run --json   # checks everything, saves nothing
mallow exec scene.mallow ops.json --json             # all ops succeed, or nothing is saved
```

```json
{"ops": [
  {"op": "add", "kind": "cube", "name": "Base", "size": [2, 0.2, 1], "preset": "concrete"},
  {"op": "add", "kind": "part-cylinder", "name": "Post", "at": [0, 0.7, 0], "size": [0.2, 1, 0.2], "preset": "steel"},
  {"op": "set", "target": "@scene", "values": {"world.strength": 0.3}},
  {"op": "view", "frame": true},
  {"op": "render", "out": "check.png", "width": 640, "height": 360, "samples": 64}
]}
```

A failed batch reports `op_index` and the reason; fix that op and rerun.
Exports and renders inside a batch run only after the scene saved. See
[references/scripting.md](references/scripting.md).

## Workflows

**Inspect first.** `mallow info file --json` lists objects (with ids,
parents, world positions, materials), materials and their users, lights,
cameras, bounds and stats. Use it before editing an unfamiliar scene.

**Discover fields, do not guess them.** `mallow schema material` (also
`light`, `camera`, `transform`, `world`, `render`, `view`, `ops`, `presets`)
prints the fields this build supports, generated from the code. `set`
accepts exactly those paths.

**Materials.** `mallow material file Obj --preset glass` or
`mallow material file Obj specular_roughness=0.3 base_color=#c0a060`.
Materials are OpenPBR Surface 1.1 (`base_*`, `specular_*`,
`transmission_*`, `subsurface_*`, `coat_*`, `fuzz_*`, `thin_film_*`,
`emission_*`, `geometry_*`). The classic `metallic`, `roughness`, `ior` and
`emission` are accepted as input aliases and saved under OpenPBR names.
Presets: `mallow presets` (the 14 OpenPBR presets such as `gold`,
`car-paint`, `jade`, `velvet`, `soap-bubble`, then simple ones such as
`concrete` and `steel`). Several materials on one object are material
slots: `mallow slot add file Obj --preset gold`, then `mallow slot assign
file Obj 1 --faces 3`. Values, real-world ranges and slots:
[references/materials.md](references/materials.md).

**Lights.** `add ... light --light point|spot|area|sun`, then aim with
`--look-at x,y,z`. Energy is watts (sun: W/m²), as in Blender. `--size`
sets a point or spot radius (half the size) or an area light's width (x)
and height (z); suns take `light.sun_angle`. Area lights also take
`light.shape=disk` and spots `light.spot_blend`. Emissive meshes (a plane
with the `emitter` preset or `material.emission_luminance`) also light the
scene.

**World.** `mallow render --world studio|courtyard|sunset|hdri:sky.hdr`
lights Rendered mode from an environment the camera also sees
(`--world-rotation`, `--world-strength`); the default `constant` is the
scene's `world.color` × `world.strength`.

**Camera.** `mallow view` moves the view camera that `render` uses by
default (`--from/--to`, `--yaw/--pitch`, `--fov`, `--frame`). Or add a
camera object and render with `--camera Name`.

**Animation.** Key objects with `mallow key insert file Obj --frame 24
transform.translation=0,1,0` (or the `insert_keyframe` op), set the range
with `mallow key range file --start 1 --end 48 --fps 24`, and render with
`mallow render file --frames scene -o out/frame_####.png --mp4 out.mp4`.
Transform, visibility, material, light and camera numbers can all be keyed.
The scene file stores values at its current frame; `mallow key frame file
F` moves it. Look at a contact sheet of the frames
(`ffmpeg -i out/frame_%04d.png -vf "scale=320:-1,tile=8x6" sheet.png`),
not just one frame.

**Geometry nodes.** A Geometry Nodes modifier builds or changes a mesh
with a node graph saved in the file. `mallow nodes modifier file Obj
--preset scatter` scatters small spheres over the surface and exposes
Density, Seed and Size (`mallow nodes input file Obj Density=20`). Build
your own with `mallow nodes add`, `link`, `set` and `expose` (or the
`add_node`, `link_nodes`... ops in `exec`), list node types and sockets
with `mallow nodes kinds`, and check the graph and its result with
`mallow nodes show`. Every edit reports the evaluated face count or the
node that failed. Guide and worked example:
[references/geometry-nodes.md](references/geometry-nodes.md).

**Parts (CAD).** `part-box`, `part-cylinder`, `part-sphere` are solids with
a feature history. `mallow` regenerates them in-process after each edit, so
`info`, `render` and `export` always see current geometry. STEP export
includes parts and closed meshes.

**Cycles reference.** `mallow blender file -o scene.py` (same `--camera`,
`--world` and `--indirect-clamp` as `render`), then
`blender -b -P scene.py -- --out ref.png --samples 128`. The
`scripts/compare-blender.sh` helper renders both and builds a side-by-side;
the repository's `scripts/shots/render-shots.sh` does it for the six render
shots.

## Conventions

- +Y is up. Lengths are metres. `--rotate` and op `rotate` are degrees;
  `transform.rotation` is radians, `transform.rotation_deg` takes degrees.
- Colours are linear RGB in 0..1. A `#rrggbb` string is sRGB and is
  converted to linear.
- Objects are addressed by unique name, or by id as `#12`. `@scene` is the
  target for `world.*`, `render.*` and `view.*`.
- Cameras look along local -Z; lights shine along local -Y. Prefer
  `look_at` over computing rotations.

## Pitfalls

- **Names must be unique.** `add` refuses a taken name. Files made elsewhere
  can repeat names; then `mallow` asks for an id (`#12`) instead of guessing.
- **Shared materials.** Several objects can use one material (scenes often
  do, and `duplicate --linked` does on purpose). Editing it changes every
  user; `mallow` adds a note saying so. Pass `--single-user` to `material`
  to give the object its own copy first.
- **Lights are invisible to the camera**, as in Blender. They show in
  reflections. To see a lamp, model it (an emissive mesh).
- **`--mode preview` is one frame** of image-based lighting from the
  `--world` environment (Studio by default). Light objects and emitters do
  not light it, and `--samples` does not apply.
- **Volumes need a closed mesh.** Fog or tinted glass is a closed,
  transmissive (`transmission_weight=1`), not thin-walled mesh with
  `transmission_depth` and `transmission_color` or `transmission_scatter`.
  Rendered mode does not yet sample lights from inside a medium, so
  scattering fog is very noisy.
- **Noise.** Rendered mode is a path tracer: 64 samples is a draft, 256 to
  1024 is clean for most scenes. `--denoise` needs the OIDN runtime.
- **STL has no units.** `export` and `import` use millimetres unless you pass
  `--unit`. Import with the unit the file was written in.
- **Visible only.** `export` writes effectively visible objects; use
  `--selected A,B` to narrow it.

## References

- [references/cli.md](references/cli.md): every command and flag, JSON output.
- [references/scripting.md](references/scripting.md): the `exec` format, ops and errors.
- [references/materials.md](references/materials.md): material fields, presets, real-world values.
- [references/geometry-nodes.md](references/geometry-nodes.md): geometry nodes, node types, a worked scatter example.
- `scripts/compare-blender.sh`: `mallow render` and Cycles side by side.
- `scripts/look.sh`: a fast low-sample PNG of a scene, for checking edits.
