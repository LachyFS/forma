# Geometry nodes

A Geometry Nodes modifier builds or changes an object's mesh with a node
graph, like Blender's Geometry Nodes. Use it for procedural work: scatter
rocks over a ground, put bolts on every point of a line, displace a surface
with noise, or build a mesh from primitives. The graph is saved in the
`.supersolid` file and stays editable, so you can come back and change a
density or seed without rebuilding anything.

Build graphs with `solid nodes` (one edit per command) or with the node
ops in a `solid exec` batch (one transaction). Both run the same ops as
the app's WebMCP tools.

## How a graph works

- The **Group input** node supplies the mesh coming into the modifier
  (the object's mesh, or the result of the modifiers above it) and the
  graph's **exposed inputs**.
- Whatever reaches the **Group output** node is the modifier's result,
  realized into one mesh. A graph starts as Group input linked straight to
  Group output, so adding the modifier changes nothing.
- **Geometry** sockets carry a geometry set: a mesh, loose points and
  instances. Points cannot be shown on their own; put meshes on them with
  Instance on points.
- **Every other socket is a field**: a value evaluated per element of the
  geometry node that reads it. A Random value linked into Instance on
  points' `scale` gives every instance its own value; Noise texture linked
  into Set position's `offset` is evaluated at every vertex.
- Inputs marked with an implicit field read it when unlinked:
  `set_position.position` (Position), `random_value.id` (ID),
  `extrude_mesh.offset` (Normal), `noise_texture.vector` (Position).
- Rotations are XYZ Euler angles in **degrees**. Lengths are metres and
  +Y is up.
- **Exposed inputs** are node inputs linked from Group input and shown as
  fields on the modifier row in the editor (Blender's group inputs). Expose
  the few values a person or agent will want to tune, such as Density, Seed
  and Size, and set them by name.
- Evaluation is deterministic. Random values and scattering depend only on
  their seeds and element IDs, so the same graph gives the same mesh on
  every machine.

## Addressing

- The object is a mesh object's name or `#id`, as everywhere in `solid`.
- The modifier defaults to the object's last Geometry Nodes modifier;
  `--modifier NAME` (op field `modifier`) picks another.
- Nodes have unique names: the name you give with `--name`, otherwise the
  type's label numbered if taken (`UV sphere`, `UV sphere.001`). `#4`
  addresses a node by id. Give nodes short role names (`Scatter`, `Rock`)
  so later edits read well.
- Sockets use snake_case names: `distance_min`, `instance`, `align_to_normal`.
  On the command line write `NODE:socket`, for example `Scatter:points`.
  Leave the socket off and `link` picks the first output that fits and the
  first free input that accepts it.
- A new link into an input replaces the old one, except Join geometry's
  `geometry`, which takes many links.

## Discover node types

```sh
solid nodes kinds                    # every type: settings, inputs with defaults, outputs
solid nodes kinds instance_on_points # one type
solid nodes kinds --json             # the same as JSON
```

Read the sockets from `kinds`; do not guess them.

| Category | Types |
| --- | --- |
| Input | `group_input`, `value`, `integer`, `vector`, `boolean`, `position`, `normal`, `index`, `id`, `object_info` (another object's transform and evaluated mesh; setting `object`) |
| Output | `group_output` |
| Mesh primitives | `mesh_cube`, `uv_sphere`, `ico_sphere`, `cylinder`, `cone`, `grid`, `mesh_line` |
| Geometry | `transform_geometry`, `join_geometry`, `set_position`, `delete_geometry`, `set_material` (selected faces take the slot holding setting `material`), `merge_by_distance` |
| Mesh | `subdivision_surface`, `extrude_mesh` |
| Point | `distribute_points_on_faces` (method `random` or `poisson`) |
| Instances | `instance_on_points`, `realize_instances` |
| Utilities | `math` (30 operations), `compare`, `random_value` (float, integer, vector, boolean), `map_range` |
| Vector | `vector_math`, `combine_xyz`, `separate_xyz` |
| Texture | `noise_texture` |

Settings (menus such as `operation`, `data_type`, `method`, `object`,
`material`) and
input values are both written as `key=value` on the command line, or as
`settings` and `values` objects in ops (setting keys are also accepted in
`values`). Vectors are `[x,y,z]`; one number fills a vector.

## Commands

All take `--json`. Every edit re-evaluates the object and prints the
result (`Result: 6724 vertices, 12801 faces`) or the node that failed.

```sh
solid nodes modifier <file> <obj> [--preset passthrough|scatter] [--name N]
solid nodes add      <file> <obj> <kind> [key=value...] [--name N] [--at x,y] [--modifier M]
solid nodes link     <file> <obj> FROM[:output] TO[:input]
solid nodes unlink   <file> <obj> TO:input [--from NODE]
solid nodes set      <file> <obj> <node> [key=value...] [--name N] [--at x,y]
solid nodes remove   <file> <obj> <node>
solid nodes expose   <file> <obj> NODE:input [--name N]
solid nodes input    <file> <obj> Name=value...
solid nodes show     <file> <obj>
```

`--preset scatter` starts from a complete graph: small ico spheres
scattered over the surface with random rotation and size, exposing
Density, Seed and Size. Start there when the task is "scatter X over Y"
and change the parts you need.

The ops, for `solid exec`:

| op | required | optional |
| --- | --- | --- |
| `add_geometry_nodes` | `target` | `preset` (`passthrough`, `scatter_on_surface`), `name` |
| `add_node` | `target`, `kind` | `modifier`, `name`, `at` ([x, y] canvas pixels), `settings`, `values` |
| `remove_node` | `target`, `node` | `modifier` |
| `link_nodes` | `target`, `from`, `to` | `modifier`, `output`, `input` |
| `unlink_nodes` | `target`, `to`, `input` | `modifier`, `from` |
| `set_node` | `target`, `node` | `modifier`, `values`, `settings`, `name`, `at` |
| `expose_input` | `target`, `node`, `input` | `modifier`, `name` |
| `set_modifier_input` | `target`, `values` | `modifier` |

## Worked example: rocks on a ground

Scatter rocks of random size over a 4 m ground plane, with the density
exposed on the modifier. Every output below is from a real run.

```sh
solid new rocks.supersolid --template studio
solid add rocks.supersolid plane --name Ground --size 4 --at 0,0.01,0 --preset clay
solid nodes modifier rocks.supersolid Ground --name Rocks
#   note: Result: 4 vertices, 1 faces        (Group input to Group output: unchanged)

# The nodes: points on the faces, a rock mesh, a random size, the placing step, a join.
solid nodes add rocks.supersolid Ground distribute_points_on_faces --name Scatter density=6 seed=2
solid nodes add rocks.supersolid Ground ico_sphere --name Rock radius=0.12 subdivisions=2
solid nodes add rocks.supersolid Ground random_value --name Size min=0.4 max=1.6 seed=7
solid nodes add rocks.supersolid Ground instance_on_points --name Place
solid nodes add rocks.supersolid Ground join_geometry --name Join

# The wiring. Join keeps the ground and adds the rocks.
solid nodes link rocks.supersolid Ground "Group input:geometry" Scatter:mesh
solid nodes link rocks.supersolid Ground Scatter:points Place:points
solid nodes link rocks.supersolid Ground Rock Place:instance
solid nodes link rocks.supersolid Ground Size:value Place:scale
solid nodes link rocks.supersolid Ground "Group input" Join
solid nodes link rocks.supersolid Ground Place Join
solid nodes link rocks.supersolid Ground Join "Group output"
#   note: Result: 4036 vertices, 7681 faces

# A field on the modifier row, then tune it by name.
solid nodes expose rocks.supersolid Ground Scatter:density --name Density
solid nodes input rocks.supersolid Ground Density=10
#   note: Result: 6724 vertices, 12801 faces

solid nodes show rocks.supersolid Ground
solid render rocks.supersolid -o rocks.png --samples 64
```

`solid nodes show` prints the graph as the evaluator sees it:

```text
Ground · Rocks
  input Density = 10.0
  #1 Group input (group_input)
  #2 Group output (group_output)
      geometry <- Join:geometry
  #3 Scatter (distribute_points_on_faces) {"method":"random"}
      mesh <- Group input:geometry
      selection = true
      density <- Group input:input_0 (Density)
      seed = 2
  #4 Rock (ico_sphere)
      radius = 0.12
      subdivisions = 2
  #5 Size (random_value) {"data_type":"float"}
      min = 0.4
      max = 1.6
      id (ID)
      seed = 7
  #6 Place (instance_on_points)
      points <- Scatter:points
      selection = true
      instance <- Rock:mesh
      rotation = [0.0,0.0,0.0]
      scale <- Size:value
      align_to_normal = false
  #7 Join (join_geometry)
      geometry <- Group input:geometry, Place:instances
  result: 6724 vertices, 12801 faces
```

The same graph as one transaction (all ops succeed or nothing is saved):

```json
{"ops": [
  {"op": "add", "kind": "plane", "name": "Ground", "at": [0, 0.01, 0], "size": 4, "preset": "clay"},
  {"op": "add_geometry_nodes", "target": "Ground", "name": "Rocks"},
  {"op": "add_node", "target": "Ground", "kind": "distribute_points_on_faces", "name": "Scatter", "values": {"density": 6, "seed": 2}},
  {"op": "add_node", "target": "Ground", "kind": "ico_sphere", "name": "Rock", "values": {"radius": 0.12, "subdivisions": 2}},
  {"op": "add_node", "target": "Ground", "kind": "random_value", "name": "Size", "values": {"min": 0.4, "max": 1.6, "seed": 7}},
  {"op": "add_node", "target": "Ground", "kind": "instance_on_points", "name": "Place"},
  {"op": "add_node", "target": "Ground", "kind": "join_geometry", "name": "Join"},
  {"op": "link_nodes", "target": "Ground", "from": "Group input", "to": "Scatter", "input": "mesh"},
  {"op": "link_nodes", "target": "Ground", "from": "Scatter", "output": "points", "to": "Place", "input": "points"},
  {"op": "link_nodes", "target": "Ground", "from": "Rock", "to": "Place", "input": "instance"},
  {"op": "link_nodes", "target": "Ground", "from": "Size", "output": "value", "to": "Place", "input": "scale"},
  {"op": "link_nodes", "target": "Ground", "from": "Group input", "to": "Join"},
  {"op": "link_nodes", "target": "Ground", "from": "Place", "to": "Join"},
  {"op": "link_nodes", "target": "Ground", "from": "Join", "to": "Group output"},
  {"op": "expose_input", "target": "Ground", "node": "Scatter", "input": "density", "name": "Density"},
  {"op": "set_modifier_input", "target": "Ground", "values": {"Density": 10}},
  {"op": "render", "out": "rocks.png", "width": 960, "height": 540, "samples": 64}
]}
```

```sh
solid exec rocks.supersolid rocks.json --dry-run   # checks every op, saves nothing
solid exec rocks.supersolid rocks.json
```

Then look at `rocks.png`. Variations:

- Random tilt: add `random_value` with `data_type=vector`,
  `max_vector=[360,360,360]`, and link its `vector` output to
  `Place:rotation`.
- Rocks that sit on a curved surface: `set Place align_to_normal=true`, or
  link `Scatter:rotation` to `Place:rotation`.
- Even spacing: `set Scatter method=poisson distance_min=0.3 density_max=40`.
- Another object as the instance: add `object_info object=Pebble` and link
  its `geometry` to `Place:instance`.
- Gold rocks: add `set_material material=Gold` (any material name), link
  `Rock:mesh` to it and its `geometry` to `Place:instance`. The ground keeps
  its own material in slot 0.

## Reading results and errors

- Every edit reports the evaluated result in its notes. `solid nodes show
  --json` gives `graph.inputs`, `graph.nodes` (settings, input values or
  links, outputs), `graph.links`, and either `graph.result` (`vertices`,
  `faces`) or `graph.error`.
- A graph that does not evaluate is still saved. The error names the node,
  for example `Node 'Scatter': This would scatter about 3200000 points,
  over the limit of 1000000; lower the density`. The object then shows the
  mesh from before the modifier, and the app shows the same message on the
  modifier row and in the node editor. Fix the named node and check the
  next note.
- Edits that cannot be made at all fail and change nothing, for example
  `No output of Rock fits an input of Scatter`.

## Limits

Counts are checked before anything is allocated, and a graph over a limit
fails with a message saying which count and what to lower:

| Quantity | Limit |
| --- | --- |
| Scattered points | 1,000,000 |
| Instances | 1,000,000 |
| Realized mesh (vertices or faces) | 2,000,000 |
| Nested instance depth | 8 |
| Nodes per graph | 128 |
| Links per graph | 384 |
| Exposed inputs | 16 |

The scatter preset with about 10,000 pebbles (800,000 faces) evaluates in
about 4 ms in a release build, so scatters of that size stay interactive
in the app. Most of the cost of a big scatter is the realized face count:
watch the `Result` notes.

## Pitfalls

- **Keep the incoming mesh if you want it.** A graph whose output is only
  the instances replaces the object's mesh with them. Join the Group input
  geometry with the result to keep both.
- **Points are not shown.** Distribute points on faces gives points; link
  them to Instance on points (or the output fails with a message saying
  so).
- **Density is per square metre** of the input surface. A 4 m by 4 m plane
  at density 10 gives about 160 points; check `show` before rendering
  something heavy.
- **Materials of scattered pieces.** Instances use the slots of the
  object that owns the modifier. Put a Set material node between the
  instance mesh and Instance on points (`add set_material material=Gold
  --name Paint`, link `Pebble:mesh` to `Paint:geometry` and
  `Paint:geometry` to `Instance:instance`); naming a material the object
  has no slot for adds the slot, reported in the notes.
- **Object info cannot read its own object**, and reference cycles between
  objects are rejected.
- **Do not hand-edit the graph JSON** in the `.supersolid` file. Use the
  commands or ops; they validate links, names and ranges.
