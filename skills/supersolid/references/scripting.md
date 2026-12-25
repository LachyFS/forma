# `solid exec`: JSON batches

`exec` is the main API for agents. It applies a list of ops to a scene as
one transaction:

```sh
solid exec scene.supersolid ops.json --dry-run --json   # validate, save nothing
solid exec scene.supersolid ops.json --json             # apply and save
cat ops.json | solid exec scene.supersolid - --json     # read the script from stdin
```

## Semantics

1. The whole script is parsed first. A malformed op (unknown `op`, unknown
   field, wrong type) fails before anything runs, with its index.
2. Ops run in order on an in-memory copy of the scene. Each op sees the
   results of the ones before it (names added earlier can be targeted later).
3. If any op fails, nothing is saved and nothing is written. The error names
   the op's index and kind.
4. After the last op, parts are regenerated and the scene is validated, then
   saved atomically.
5. `export` and `render` ops run after the save, on a snapshot of the scene
   as it was at that point in the script. So a render placed between two
   edits shows the first edit only. Their format, folder, selection, size and
   camera are checked in step 2 like any op. A failure while writing the
   output (a full disk, no GPU) comes after the save and reports
   `"saved": true`: fix that step and run it alone, because running the
   batch again would apply its edits twice.
6. `--dry-run` does steps 1 to 4 without saving and skips exports and
   renders. Use it before every real run on a scene you care about.

Relative paths in `import`, `export` and `render` are relative to the
current working directory, not to the script or the scene.

## Format

A JSON array of ops, or an object with an `ops` array:

```json
{"ops": [{"op": "add", "kind": "cube", "name": "Box"}]}
```

Each op is an object tagged by `op`. Unknown fields are errors, so typos do
not pass silently. The full JSON Schema is `solid schema ops`.

## Ops

Vectors are `[x, y, z]`. Angles are degrees unless the field says radians.

| op | required | optional |
| --- | --- | --- |
| `add` | `kind` | `name`, `at`, `rotate` (degrees), `scale`, `size`, `look_at`, `parent`, `light`, `preset`, `values` |
| `set` | `target`, `values` | |
| `remove` | `target` | `children` (bool) |
| `duplicate` | `target` | `name`, `linked` (bool), `at` |
| `rename` | `target`, `name` | |
| `parent` | `target` | `parent` (omit or null to clear), `keep_transform` (default true) |
| `material` | `target` | `slot` (default 0), `preset`, `values`, `single_user` (bool) |
| `add_material_slot` | `target` | `material` (existing name), `preset`, `name` |
| `remove_material_slot` | `target`, `slot` | |
| `move_material_slot` | `target`, `slot`, `to` | |
| `set_slot_material` | `target`, `slot` | `material` (existing name), `preset`, `name` |
| `assign_material_slot` | `target`, `slot` | `faces` (indices), `all` (bool) |
| `select_material_slot` | `target`, `slot` | |
| `view` | | `from`, `to`, `yaw`, `pitch`, `fov`, `orthographic`, `frame` (bool), `objects`, `aspect` |
| `import` | `path` | `name`, `unit` (`mm`, `cm`, `m`, `in`) |
| `export` | `path` | `selected` (names), `unit` |
| `render` | `out` | `width`, `height`, `samples`, `mode`, `camera`, `backend`, `denoise`, `exposure`, `time_limit` (seconds), `indirect_clamp`, `world`, `world_rotation` (degrees), `world_strength` |
| `insert_keyframe` | `target` | `frame` (default: current), `paths`, `values`, `ease`, `interpolation`, `easing`, `handles` |
| `delete_keyframe` | `target` | `frame` (default: current), `all` (bool), `paths` |
| `set_frame` | `frame` | |
| `set_frame_range` | | `start`, `end`, `fps` |
| `set_interpolation` | `target` | `paths`, `frames` (default: every key), `ease`, `interpolation`, `easing`, `handles` |
| `add_geometry_nodes` | `target` | `preset` (`passthrough`, `scatter_on_surface`), `name` |
| `add_node` | `target`, `kind` | `modifier`, `name`, `at` ([x, y] canvas pixels), `settings`, `values` |
| `remove_node` | `target`, `node` | `modifier` |
| `link_nodes` | `target`, `from`, `to` | `modifier`, `output`, `input` |
| `unlink_nodes` | `target`, `to`, `input` | `modifier`, `from` |
| `set_node` | `target`, `node` | `modifier`, `values`, `settings`, `name`, `at` |
| `expose_input` | `target`, `node`, `input` | `modifier`, `name` |
| `set_modifier_input` | `target`, `values` | `modifier` |

- `kind`: `cube sphere cylinder torus plane cone part-box part-cylinder
  part-sphere light camera empty`.
- `light`: `point spot area sun` (with `kind: "light"`).
- `size`: a number (largest dimension) or `[x, y, z]` in metres.
- `values` (on `add`, `set`, `material`): an object of dotted keys, exactly
  like `solid set` arguments but with JSON values. On `material`, keys are
  material fields without the `material.` prefix.
- `target`: an object name, an id (`"#12"`), or `"@scene"` for `set` with
  `world.*`, `render.*` and `view.*`.
- `view`: give `from` and `to`, or `yaw`/`pitch` around the current target,
  or `frame: true` to fit everything visible (or `objects`).

- Keyframes: `insert_keyframe` keys `paths` at their current values and
  `values` (dotted keys, as on `set`) at new values. With neither it keys
  location, rotation and scale. Group paths expand (`location`,
  `transform`, `material.base_color`); `transform.rotation_deg` takes
  degrees, curves store radians. `ease` is a preset (`smooth`, `linear`,
  `constant`, `ease-in`, `ease-out`, `ease-in-out`, `back`, `bounce`,
  `elastic`); `interpolation`, `easing` and `handles` set the parts
  directly. Frames are numbers and may be fractional.
- `set_frame` moves the playhead and evaluates every animated value there.
  An unkeyed edit to an animated value holds only until the frame changes.

- Material slot ops: slots count from 0; each face uses one. Remove moves
  the slot's faces to the slot above, move keeps every face's material, and
  add, remove and move apply to every object sharing the mesh.
  `select_material_slot` returns the slot's faces in the step's `faces`
  (in the Studio it also selects them). See `materials.md`.

- Geometry node ops edit an object's Geometry Nodes modifier (the last one
  unless `modifier` names it). Nodes are addressed by name or `"#id"`,
  sockets by the snake_case names `solid nodes kinds` lists. Each op's
  note reports the evaluated result or the node that failed. See
  `geometry-nodes.md` for the node types and a worked example.

`add`, `set`, `remove`, `duplicate`, `rename`, `parent`, `material`,
`view`, the material slot ops, the keyframe ops and the geometry node ops
are the scene ops
shared with the WebMCP tools. `import`,
`export` and `render` touch files and exist only in the CLI.

## Result

```json
{
  "ok": true,
  "file": "scene.supersolid",
  "dry_run": false,
  "saved": true,
  "steps": [
    {"index": 0, "op": "add", "id": 19, "name": "Base"},
    {"index": 1, "op": "export", "path": "base.stl", "deferred": true}
  ],
  "outputs": [{"path": "base.stl", "format": "stl", "objects": ["Base"]}],
  "notes": ["op 1: STL written in mm"]
}
```

On failure (exit code 1):

```json
{
  "ok": false,
  "error": "op 3 (set) failed: Invalid value for `material.roughness`: Expected a number, got `abc` · nothing was saved",
  "op_index": 3,
  "op": "set",
  "saved": false
}
```

## Patterns

Build, look, adjust:

```json
[
  {"op": "add", "kind": "plane", "name": "Floor", "size": [10, 0, 10]},
  {"op": "material", "target": "Floor", "preset": "concrete"},
  {"op": "add", "kind": "sphere", "name": "Ball", "at": [0, 0.5, 0], "size": 1, "preset": "copper"},
  {"op": "add", "kind": "light", "light": "area", "name": "Key", "at": [-3, 4, 3],
   "look_at": [0, 0.5, 0], "values": {"light.energy": 1200, "light.width": 1.5, "light.height": 1.5}},
  {"op": "set", "target": "@scene", "values": {"world.color": "#9fb4d0", "world.strength": 0.3}},
  {"op": "view", "from": [0, 2.5, 7], "to": [0, 0.5, 0], "fov": 35},
  {"op": "render", "out": "look.png", "width": 640, "height": 360, "samples": 64}
]
```

A camera object to render through:

```json
[
  {"op": "add", "kind": "camera", "name": "Hero", "at": [4, 2, 6], "look_at": [0, 0.5, 0],
   "values": {"camera.focal_length_mm": 50}},
  {"op": "render", "out": "hero.png", "camera": "Hero", "samples": 256}
]
```

Repeated objects (names must be unique, so number them):

```json
[
  {"op": "add", "kind": "cylinder", "name": "Post 1", "at": [-2, 0.5, 0], "size": [0.2, 1, 0.2]},
  {"op": "duplicate", "target": "Post 1", "name": "Post 2", "linked": true, "at": [0, 0.5, 0]},
  {"op": "duplicate", "target": "Post 1", "name": "Post 3", "linked": true, "at": [2, 0.5, 0]}
]
```

A two-second hop, keyed at three frames, then rendered as a sequence with
`solid render scene.supersolid --frames scene -o out/frame_####.png --mp4 out/hop.mp4`:

```json
[
  {"op": "add", "kind": "cube", "name": "Hero", "at": [-1.5, 0.5, 0], "preset": "red-plastic"},
  {"op": "set_frame_range", "start": 1, "end": 48, "fps": 24},
  {"op": "insert_keyframe", "target": "Hero", "frame": 1,
   "values": {"transform.translation": [-1.5, 0.5, 0], "transform.rotation_deg": [0, 0, 0]}},
  {"op": "insert_keyframe", "target": "Hero", "frame": 24,
   "values": {"transform.translation": [0, 1.6, 0], "transform.rotation_deg": [0, 90, 45]}},
  {"op": "insert_keyframe", "target": "Hero", "frame": 48, "ease": "ease-in-out",
   "values": {"transform.translation": [1.5, 0.5, 0], "transform.rotation_deg": [0, 180, 0]}},
  {"op": "set_frame", "frame": 30}
]
```

Editing a part's features: `solid info --json` shows each part's
features; `set` accepts `part.*` paths into the serialized feature history,
and the part is regenerated after the batch.
