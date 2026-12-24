# Polygon modelling

Supersolid's polygon modelling lives in `supersolid-core` and is plain Rust over
plain data: no UI, GPU or kernel types. This document describes the mesh data
model, the conventions every edit operator follows, the operators themselves,
UV unwrapping, and the non-destructive modifier stack. Blender names are given
for orientation; behaviour differences are listed under each section.

## Mesh data model

A `Mesh` stores positions and polygon faces (`faces: Vec<Vec<u32>>`, 3 to 4096
corners, counter-clockwise when seen from outside). `Mesh::validate` enforces
the invariants every tool relies on: indices in range, no repeated vertex in a
face, nonzero area, simple and triangulable polygons, finite coordinates within
1e8, and at most two million vertices and faces.

Optional per-element data lives in `Mesh::attributes` (`MeshAttributes`):

| Attribute | Storage | Notes |
| --- | --- | --- |
| UV maps | `uv_maps[m].uvs[face][corner]` | Up to 8 named maps; `active_uv_map` picks the default. Per corner, so seams are free. |
| Weight layers | `weights[l].weights[vertex]` | Up to 64 named per-vertex layers (Blender's vertex groups). |
| Seams | `seams: BTreeSet<[u32; 2]>` | Sorted vertex pairs; unwrapping cuts along them. |
| Sharp edges | `sharp_edges: BTreeSet<[u32; 2]>` | Sorted vertex pairs. |

Primitives carry a `UVMap`. Every field is `serde(default)` and skipped when
empty, so `.supersolid` files written before attributes load unchanged and meshes
without attributes serialize byte for byte as before. `Mesh::append` joins
meshes, matching layers by name.

## Attribute-preserving construction

Tools build their output with `MeshBuilder`, which records provenance:

- each new vertex has a weighted mix of source vertices (`add_vertex`,
  `copy_vertex`, `lerp_vertex`);
- each new face has an origin face, and each corner a mix of source corners,
  derived from the vertex mix restricted to the origin face
  (`add_face`), interpolated by mean value coordinates at the corner's new
  position (`add_face_interpolated`, exact for linear UV layouts), or given
  explicitly (`add_face_with_corners`).

`finish` interpolates every UV map and weight layer, carries face groups, keeps
a seam or sharp flag on any new edge that lies along a flagged source edge
(`inherit_edge` covers other cases) and validates. Meshes without attributes
skip the bookkeeping entirely. Merges go through `Mesh::weld_vertices`, which
keeps corner UVs per face, averages weights, splits faces that revisit a vertex
and removes collapsed or internal faces.

`MeshTopology` gives compact edge, corner, vertex and face adjacency.
`MeshSelection` holds vertex, edge (sorted pairs) and face sets with Blender's
select-mode flushing (`flush`, `flush_down`, `implied_faces`).

## Operator conventions

Edit operators are methods on `Mesh`. They are transactional (the mesh is
unchanged on error), take a `MeshSelection` and an options struct, and return
the selection of the geometry they produced, flushed for every select mode.
Options structs are `serde(default)` with Blender's defaults. Every operator
estimates its output and refuses to exceed the two million vertex and face
limits before allocating, bounds its iterations, and returns an error instead
of panicking on bad input.

## Edit operators

All operators below are `Mesh` methods unless marked `Scene`. Options structs
are listed in parentheses.

### Selection

| Operator | Method | Notes |
| --- | --- | --- |
| Edge loop, ring | `select_edge_loop`, `select_edge_ring` | Loops stop at poles, boundaries and non-quads like Blender. |
| Face loop | `select_face_loop` | Quad strips through an edge. |
| All, none, invert | `select_all`, `select_none`, `select_invert` | Respect the select mode. |
| More, less | `select_more`, `select_less` | Grow or shrink by one ring of faces or edges. |
| Linked | `select_linked` (`SelectLinkedOptions`) | Delimits by seam, sharp edge or normal angle. |
| Boundary loop, non-manifold | `select_boundary_loop`, `select_non_manifold` (`SelectNonManifoldOptions`) | |
| Similar | `select_similar` (`SelectSimilarOptions`, `SimilarKind`, `SimilarCompare`) | Face area, perimeter, normal, coplanar, sides; edge length, direction, face count, seam, sharp; vertex normal, edge and face count. Threshold with equal, greater or less. |
| Shortest path | `shortest_path(from, to, ShortestPathOptions)` | Dijkstra over vertices, edges or faces by length or topology (`PathMetric`). |

### Cutting and joining

| Operator | Method | Notes |
| --- | --- | --- |
| Loop cut and slide | `loop_cut(edge, LoopCutOptions)` | N cuts across a quad ring, slide in (-1, 1), smoothness; `even` keeps one loop the same distance from a side. `loop_cut_preview` gives the new loops without cutting, for hover. |
| Bridge edge loops | `bridge_edge_loops(selection, BridgeOptions)` | Open, closed or paired loops, segments (linear), twist, reverse, merge. |
| Knife | `knife_cut(selection, polyline, view_direction, KnifeOptions)` | Projects along the view direction, or from an eye point for a perspective view; optional cut through and only selected. |
| Bisect | `bisect(selection, point, normal, BisectOptions)` | Clear inner or outer, fill caps (n-gon, or ear-clipped when the outline has holes). |
| Merge | `merge_vertices(selection, MergeMode)` | Center, cursor, collapse (per connected group), first, last. |
| Merge by distance | `merge_by_distance_selected(selection, distance)` | Returns the merged count. |
| Dissolve | `dissolve_vertices`, `dissolve_edges`, `dissolve_faces` | Returns a `DissolveReport` with skipped joins that would be invalid. |
| Limited dissolve | `limited_dissolve(selection, LimitedDissolveOptions)` | Angle limit with seam, sharp and UV delimits. |
| Separate | `separate_faces`, `loose_parts`; `Scene::separate_selected`, `Scene::separate_loose_parts` | New objects keep the transform, parent, collections and materials. |
| Join | `Scene::join_meshes(target, others)` | Bakes relative transforms; keeps the target's materials. |

### Building geometry

| Operator | Method | Notes |
| --- | --- | --- |
| Extrude region | `extrude_region_along_normals(selection, distance, ExtrudeAlongNormalsOptions)` | Region boundary walls; even thickness option. `extrude_region` (existing) moves along a vector. |
| Extrude individual | `extrude_individual_faces`, `extrude_edges`, `extrude_vertices` | Edges extrude into quads (interior edges make fins). Meshes store faces only, so vertex extrusion works on boundary edges whose two ends are selected. |
| Inset | `inset_faces(faces, InsetOptions)` | Region or individual, thickness, depth, even and relative offset. |
| Bevel | `bevel(selection, BevelOptions)` | Edges or vertices, N segments, superellipse profile, four width modes, clamp overlap, loop slide, concave edges. Sharp miters only. |
| Spin | `spin(selection, SpinOptions)` | Sweep faces, edges or vertices around an axis; merged full turns; duplicate mode. |
| Screw | `screw(selection, ScrewOptions)`, `screwed(ScrewOptions)` | Spin with an offset per turn and a turn count. |
| Poke | `poke_faces(selection, PokeOptions)` | Weighted, mean or bounds center with offset. |
| Grid fill | `grid_fill(selection, GridFillOptions)` | One closed boundary loop of even length. |
| Make face, fill holes | `make_face`, `fill_holes(FillHolesOptions)` | |
| Mirror | `mirror_geometry(selection, Axis, pivot, MirrorOptions)` | Duplicate or flip in place, weld on the plane, optional U flip. |
| Smooth | `smooth_vertices`, `laplacian_smooth`; pure `smoothed`, `laplacian_smoothed` | Uniform Laplacian, and implicit cotangent smoothing with volume preservation. Optional per-vertex weights. |
| Proportional editing | `ProportionalFalloff`, `proportional_weights`, `apply_proportional_transform` | Blender's falloff curves (smooth, sphere, root, inverse square, sharp, linear, constant, random); straight, connected-only or view-projected distance. |

### Whole-mesh operations

These return a new mesh and back the modifiers of the same name.

| Operation | Method | Notes |
| --- | --- | --- |
| Decimate | `decimated(DecimateOptions)` | Quadric error edge collapse to a triangle ratio. Keeps borders, optionally UV seams, symmetry about an axis plane, vertex group restriction; rejoins untouched quads unless triangulating. Closed manifold input stays closed. |
| Voxel remesh | `remeshed_voxel(VoxelRemeshOptions)` | Even quad surface from a voxel grid, optional adaptivity, voxel budget up to 2^27, weights copied from the nearest vertex. |
| Boolean | `boolean(other, BooleanOperation, BooleanOptions)` | Union, difference or intersection with exact predicates (Blender's Exact solver). Shares vertices along cut curves, so closed operands give a closed result; coplanar and touching faces are handled. Open operands count as enclosing what their surface covers more than half of all around; an optional hole tolerant mode is for damaged ones. |

Existing destructive tools (`triangulate_faces`, `flip_faces`,
`recalculate_normals`, `bevel_edges`, `subdivide`, `extrude_region`,
`inset_region`, `duplicate_faces`, `delete_elements`, `merge_by_distance`)
are unchanged and also preserve attributes.

## UV unwrapping

| Operation | Method | Notes |
| --- | --- | --- |
| Unwrap | `unwrap(faces, UnwrapOptions)` | Splits charts at seams, non-manifold edges and the face set border, flattens each with ABF++ (`UnwrapMethod::AngleBased`, Blender's default, falling back to LSCM) or LSCM (`Conformal`), then packs. Returns an `UnwrapReport` with per-chart distortion. `unwrap_cancellable` can be called off from another thread. |
| Smart UV project | `smart_uv_project(faces, SmartProjectOptions)` | Groups faces by normal within the angle limit, projects, packs. Respects seams. |
| Cube, cylinder, sphere | `cube_project`, `cylinder_project`, `sphere_project` | |
| Islands | `uv_islands`, `seam_charts`, `seams_from_islands` | `seams_from_islands` only adds seams. |
| Pack | `pack_uv_islands(faces, PackOptions)`, `average_island_scale` | Minimum-area rectangle rotation, skyline packing of bounding rectangles, margins that hold after scaling. |

Charts that are not discs are cut before flattening: a closed sphere along a
shortest path, a torus along a tree-cotree cut graph. Layout is sparse least
squares (Jacobi preconditioned conjugate gradients, f64, bounded and
deterministic). If ABF does not converge LSCM is used, and if a result folds
over, LSCM and then a convex embedding are tried. Large charts take seconds
with ABF (see benchmarks).

## Modifier stack

Mesh objects carry `modifiers: Vec<Modifier>` in `ObjectData::Mesh`
(`serde(default)`, omitted when empty). A `Modifier` has a unique name, an
`enabled` switch, `show_in_viewport` and `show_in_render`, and a tagged
`ModifierKind` with its settings, serialized as for example
`{"type": "subdivision", "levels": 2}`. Missing settings take their defaults;
an unknown type from a newer version loads as `Unsupported`, passes its input
through and is written back unchanged.

Evaluation is pure: `evaluate_modifiers(base, &modifiers)` runs the active
modifiers in order and fails on the first error;
`evaluate_modifiers_with(base, &modifiers, &ModifierContext)` adds the
evaluation mode and a resolver for referenced objects; and
`evaluate_modifier_stack` is the lenient form the scene uses, which skips a
failing modifier, keeps its input and reports a `ModifierIssue`. A boolean that
removes everything is not a failure: it leaves an empty mesh, with an issue
that says so, and the modifiers after it do not run.

### Scene integration

The scene evaluates stacks lazily behind `&Scene`:

- `Scene::mesh_instance(id)` and `mesh_instances()` return the viewport
  evaluation in `MeshInstance::mesh`, so rendering, picking, bounds, surface
  queries and OBJ/STL export see modified geometry with no changes.
  `MeshInstance::base_mesh` is the editable mesh.
- `mesh_instance_for(id, EvalMode::Render)` and `mesh_instances_for` evaluate
  with render settings (for example render subdivision levels).
- `cage_instance(id)` and `pick_cage(ray)` use the base mesh, so element
  indices match the data edit tools change.
- `evaluated_mesh(id, mode)` and `modifier_issues(id, mode)` expose the result
  and the modifiers that failed.
- `add_modifier`, `set_modifier`, `remove_modifier`, `move_modifier` and
  `object_modifiers(_mut)` edit stacks with validation and unique names.
- `apply_modifier(id, index)` bakes one modifier into the base mesh (as if it
  were first, viewport settings) and `apply_modifiers(id)` bakes the whole
  stack; linked mesh data is made single-user first.

Each object keeps an append-only cache of evaluations keyed by a hash of
everything the result depends on: base mesh contents including attributes,
active modifiers' settings, evaluation mode, and the relative transforms and
evaluated meshes of referenced objects. It also keeps the hash of the base mesh
until the next mutable access, and the mesh entering the modifier edited last,
so changing one modifier runs only it and those after it. Shared access can only add entries, so `&Mesh`
references stay valid without `unsafe`; mutable scene accessors
(`object_mut`, `mesh_mut`, `object_mesh_mut`) prune each cache to its two
latest entries. Cloning a scene shares the latest result, and history
snapshots drop caches. Referenced objects resolve through their own evaluated
meshes; dependency cycles and chains deeper than 16 are reported as issues,
and removing an object clears references to it.

### Modifiers

| Modifier | Settings | Notes |
| --- | --- | --- |
| Mirror | axes, bisect (with flip), mirror object, merge and distance, clipping, UV flip and offset | Mirrored faces are reversed; vertices within the merge distance of their mirror image move onto the plane and weld; corners of a slot or step too shallow for that weld where they are. Bisect cuts with `Mesh::bisect` and keeps the side the axis points to (the other side with flip). `MirrorModifier::clip_positions` implements clipping for edit tools. |
| Array | count, relative, constant and object offsets, merge (and first/last) with distance, per-copy UV offset | Merge pairs are found once between the first two copies, as in Blender. |
| Subdivision Surface | viewport and render levels (0 to 6), Catmull-Clark or Simple, keep corners | Shares its step with the destructive Subdivide tool. UVs interpolate linearly. |
| Solidify | thickness, offset, even thickness, rim fill, rim only, flip, vertex group and factor | Simple mode. Zero-thickness vertices weld so rims collapse cleanly. |
| Weld | distance, all or connected, vertex group | Wraps Merge by Distance; connected mode only collapses short edges. |
| Displace | strength, midlevel, normal or axis direction, built-in noise texture, local or UV coordinates, vertex group | Seeded Perlin noise (fBm, turbulence, ridged). Without a texture the whole mesh shifts by `(1 - midlevel) * strength`. Polygons that fold over themselves are split into triangles. |
| Triangulate | quad method (beauty, fixed, alternate, shortest, longest), n-gon method (beauty, clip), minimum vertices | Non-convex quads always use their valid diagonal. |
| Wireframe | thickness, offset, even thickness, boundary, replace original | Closed square beams; a closed input gives a closed output. |
| Bevel | edges or vertices, width and width mode, segments, profile, limit (none, angle, vertex group), clamp overlap, loop slide | Default limit is 30 degrees, as in Blender. |
| Smooth | factor, repeat, axes, vertex group | Uniform Laplacian. Polygons that fold over themselves are split into triangles, here and in Laplacian Smooth. |
| Laplacian Smooth | lambda, repeat, preserve volume, cotangent weights, boundary, axes, vertex group | Lambda is normalized, so it is not on Blender's scale. Settings that would take more than about two seconds on the mesh are refused with an issue. |
| Screw | axis (or axis object), angle, screw offset, iterations, viewport and render steps, merge | Sweeps the open boundary of the input; closed inputs fail. |
| Decimate | Collapse: ratio, symmetry, triangulate, preserve seams, vertex group and factor. Planar: angle limit and delimits | Quadric error collapse that keeps UVs and weights; planar mode is limited dissolve. Un-subdivide is not available. |
| Remesh | voxel size, adaptivity, voxel budget, transfer weights | Voxel mode only. Output is a closed quad surface; UVs are dropped. Fails with a suggested voxel size when the grid exceeds the budget. |
| Boolean | operation (union, difference, intersect), object, hole tolerant | Uses the other object's evaluated mesh placed by the relative transform (a reflection keeps it outward). Without an object the input passes through, as in Blender. A mesh reference: cycles are rejected. |
| Geometry Nodes | a node graph (`GeometryGraph`) and its exposed input values | See [Geometry Nodes](#geometry-nodes). Object Info nodes reference other meshes; cycles are rejected. |

All modifiers keep UV maps, weight layers and seam and sharp flags aligned
with the output topology.

### Geometry Nodes

`supersolid_core::geometry_nodes` implements Blender's Geometry Nodes
modifier with 36 node types (mesh primitives, transform, join, set
position, delete, merge by distance, subdivision, extrude, distribute
points on faces, instance on points, realize, math, vector math, compare,
random value, map range, combine and separate XYZ, noise texture, object
info and the input nodes). The graph is the same `NodeGraph<K>` container
as shader graphs, with `GeoNodeKind` as its kind, so the app's node editor,
validation and serialization are shared.

- Geometry sockets carry a `GeometrySet`: an optional mesh, point cloud and
  instances, each behind an `Arc` so passing geometry along a link is
  cheap. Instances hold transforms and references to other geometry sets,
  nested up to 8 deep.
- Every other socket is a lazily evaluated `Field`. A geometry node that
  reads a field evaluates it over its own domain (vertices for Set
  position, points for Instance on points, instances for a Delete geometry
  on instances) through a `FieldContext` with position, normal, index and
  ID.
- The Group Output geometry is realized into one mesh. Natively, outputs
  of 100,000 faces or more are filled on up to 8 threads
  (`std::thread::scope`); the wasm build fills in one pass.
- Randomness depends only on seeds and element IDs (a scattered point's ID
  hashes its triangle and sample number), so results are deterministic.
- Every count is checked before allocating: 1,000,000 scattered points,
  1,000,000 instances, 2,000,000 realized vertices or faces, primitive
  resolutions. Failures are `NodeError`s naming the node; the scene reports
  them as the modifier's issue and the app shows them on the modifier row
  and the node.
- Exposed inputs (up to 16) are Group Input outputs with a name, type,
  value and range. The modifier row shows them as fields, and the cache
  fingerprint ignores node positions so moving nodes does not re-evaluate.

Distribute Points on Faces matches Blender 5.0.1's point counts, though not
its exact positions (the random streams differ). Same surfaces, settings
and seeds 0 to 4 (Poisson: seeds 0 to 2), counted in Blender headless with
Points to Vertices:

| Case | Blender 5.0.1 | Supersolid |
| --- | --- | --- |
| 4 m plane, random, density 10 | 160 for every seed | 160 for every seed |
| UV sphere 32 x 16, r 1 (expected 1,246.6), random, density 100 | 1,241 to 1,272, mean 1,254.6 | 1,236 to 1,251, mean 1,242.4 |
| 4 m plane, Poisson, distance 0.1, density max 1,000 | 971 to 974, mean 972.3 | 969 to 977, mean 973.7 |

Like Blender, the random method gives each triangle `floor(area × density)`
points plus one more with the fractional part as probability, so flat
surfaces with whole expected counts come out exact.

### Limits

An object has at most 64 modifiers. Every modifier refuses outputs above two
million vertices or faces before allocating and validates its output. In the
scene a failure skips the modifier and is reported; it never panics.

## Benchmarks

Measured on the development machine (Apple silicon) in the dev profile, which
optimizes `supersolid-core` at level 2. Medians of 9 runs unless noted.
Timings are observations, not pass or fail thresholds.

Subdivision Surface on a 10,000-face quad torus
(`cargo run -p supersolid-core --bin modifier-bench`):

| Level | Output faces | With a UV map | Without attributes |
| --- | --- | --- | --- |
| 1 | 40,000 | 7.9 ms | 5.4 ms |
| 2 | 160,000 | 38.9 ms | 24.6 ms |
| 3 | 640,000 | 168.8 ms | 108.2 ms |

Decimate (Collapse) on a triangulated UV sphere with one UV map and one weight
layer (`cargo run -p supersolid-core --bin decimate-bench`):

| Input triangles | Ratio | Output triangles | Time |
| --- | --- | --- | --- |
| 9,800 | 0.5 | 4,900 | 6.7 ms |
| 9,800 | 0.1 | 980 | 10.4 ms |
| 99,224 | 0.5 | 49,612 | 70.4 ms |
| 99,224 | 0.1 | 9,922 | 123.8 ms |

Voxel remesh of a unit sphere at voxel size 0.02 (46,902 output faces) takes
35.8 ms. Boolean of two overlapping 9,800-triangle spheres (same bench) takes
15.8 ms for union, 14.8 ms for intersect and 15.3 ms for difference.

UV unwrap of one sphere chart, single run
(`cargo test -p supersolid-core --test uv -- --ignored --nocapture`):

| Triangles | Angle based | Conformal |
| --- | --- | --- |
| 10,000 | 344 ms | 108 ms |
| 40,000 | 2.9 s | 1.07 s |

Smart UV Project on the 10,000-triangle sphere takes 3.1 ms.

Geometry nodes in a release build, medians of 9 runs
(`cargo run --release -p supersolid-core --bin geometry-nodes-bench`):

| Case | Output | Time |
| --- | --- | --- |
| Realize 10,000 instances of a 528-triangle UV sphere | 2,880,000 faces | 5.6 ms |
| Scatter on surface preset, about 10,000 pebbles of 80 faces | 800,320 faces | 3.6 ms |
| Distribute points on faces, random | 99,977 points | 0.41 ms |
| Distribute points on faces, Poisson (distance 0.05) | 22,175 points | 36.8 ms |

The first case calls `GeometrySet::realize` with a raised limit; inside
the modifier, 2,880,000 faces is over the realized mesh limit and fails
with a message asking for fewer instances.

## Known limits

- Meshes store faces only: there are no loose edges or vertices as
  modelling elements, so vertex extrusion, spin of a lone vertex and similar
  Blender operations work only where an edge belongs to a face.
- Bevel builds sharp miters only (patch and arc are rejected) and does not
  harden normals; corners where other than three edges meet use an
  approximate patch.
- Loop cut has no even slide and rejects rings that cross the same quad twice.
  Grid fill takes one closed loop. Bridge interpolates linearly.
- Knife rejects self-crossing paths inside a face. Bisect fill needs exactly
  one side cleared.
- Select Similar has no material or UV based kinds.
- Spin and screw copy faces only in duplicate mode, and a merged full turn of
  a region still attached to other faces is rejected.
- Join keeps only the target's materials, because meshes have no per-face
  material index.
- Laplacian Smooth's lambda is normalized and not on Blender's scale.
- Unwrap has no multigrid solver; packing uses bounding rectangles, not
  island outlines.
- Decimate has no Un-Subdivide mode; with symmetry, edges from the mirror
  plane to a vertex off it never collapse. Remesh has Voxel mode only, drops
  UVs and needs a closed input thicker than one voxel.
- Boolean has no self-intersection mode and handles at most 200,000
  triangles per operand. Faces crossed by a cut come out as triangles. Where
  operands touch along a line or at a point, a difference is non-manifold
  there (the exact answer, as in Blender). The second operand may move by a
  few float units in the last place when snapped onto the first. An empty
  result is an error (`EmptyResult`); a modifier stack shows nothing instead.
- Subdivision Surface interpolates UVs linearly (no UV smoothing options).
- Modifier references resolve through the scene: Mirror, Array, Screw and
  Boolean object references need `Scene` evaluation, and the pure functions
  report a clear error for them.
