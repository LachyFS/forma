---
name: meshmallow
description: Create, edit, inspect, render and export Meshmallow 3D scenes (.mallow files) headlessly with the `mallow` CLI. Use when asked to build or change a Meshmallow scene, add objects, lights or cameras, set materials, animate with keyframes, render a PNG, an image sequence or an MP4, export OBJ/STL/STEP, import models, or produce a Blender/Cycles reference render of a Meshmallow scene.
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
- The user wants geometry in or out: OBJ, STL, STEP.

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
mallow set scene.mallow Ball material.roughness=0.15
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
`mallow material file Obj roughness=0.3 base_color=#c0a060`. Presets:
`mallow presets`. Values and real-world ranges:
[references/materials.md](references/materials.md).

**Lights.** `add ... light --light point|spot|area|sun`, then aim with
`--look-at x,y,z`. Energy is watts (sun: W/m²). Emissive meshes (a plane
with the `emitter` preset or `material.emission`) also light the scene.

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

**Parts (CAD).** `part-box`, `part-cylinder`, `part-sphere` are solids with
a feature history. `mallow` regenerates them in-process after each edit, so
`info`, `render` and `export` always see current geometry. STEP export
includes parts and closed meshes.

**Cycles reference.** `mallow blender file -o scene.py`, then
`blender -b -P scene.py -- --out ref.png --samples 128`. The
`scripts/compare-blender.sh` helper renders both and builds a side-by-side.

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
- **Light objects in `mallow render`.** Meshmallow's renderer lights scenes
  from emissive meshes and the world only. `mallow render` stands in an
  emissive sphere (point), disk (area) or distant disk (sun) with matching
  radiance, and these stand-ins are visible to the camera. Spot lights are
  skipped with a note. Use `--no-light-proxies` to ignore light objects.
- **`--mode preview` is one frame** of image-based lighting from the
  Studio (or `--environment`) rig. The world, light objects and emitters do
  not light it, and `--samples` does not apply.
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
- `scripts/compare-blender.sh`: `mallow render` and Cycles side by side.
- `scripts/look.sh`: a fast low-sample PNG of a scene, for checking edits.
