# Architecture

Supersolid's main crates are below. Scene data — meshes, sketches and parametric
part histories alike — is plain serializable data, independent of UI, GPU
resources and the CAD kernel; the native app owns interaction and coordinates
the renderer and the CAD kernel through workers. Meshes and parts meet at one
boundary: a part's cached tessellation is an ordinary mesh data block, so every
consumer of meshes (rendering, picking, measurements, OBJ/STL) handles parts
without knowing about B-reps.

| Crate | Responsibility |
| --- | --- |
| `supersolid-core` | The scene graph and its data: indexed polygon meshes and their tools (primitives, subdivision, extrusion/inset, convex bevels, triangulation, normal orientation), sketches with their planar arrangement into profiles, part feature histories, materials, object transform/origin utilities, camera, picking, history and scene/OBJ/STL I/O. |
| `supersolid-cad` | B-rep CAD on the [truck](https://github.com/ricosjp/truck) kernel: part regeneration from feature histories, robust booleans, tessellation into grouped Supersolid meshes, part ↔ mesh conversion, STEP I/O, and the crash-isolated worker process and host. |
| `supersolid-render` | Native Metal and wgpu compute pipelines, shared triangle/BVH upload and light transport, progressive film, immutable display frames and PNG readback. |
| `supersolid-update` | Authenticated full-package updates: signed release metadata, verified downloads. No GUI or installation policy. |
| `supersolid` (`crates/supersolid-app`) | GPUI workspace, built as a library whose `run_studio` opens the studio on a GPUI application and as the native `supersolid` executable that adds the process-level pieces (CAD worker mode, update startup, command-line harnesses): commands, inspector, outliner, transforms, Draw mode, the CAD host integration, feature timeline and direct-modelling tools, native dialogs, viewport overlays, render scheduling, the startup scene, and the smoke and UI-capture harnesses. |
| `supersolid-web` | The browser build (`wasm32-unknown-unknown`): a GPUI 0.3 web entry point, in-browser CAD through the in-process host, and WebMCP tools for in-browser agents. See [WEB.md](WEB.md) and [WEBMCP.md](WEBMCP.md). |

`supersolid-core` and `supersolid-cad` also build for the browser. There,
file I/O gives way to byte-based scene, OBJ and STL I/O, and CAD runs in the
page through `InProcessHost` instead of a worker process (see below).

## Scene and geometry

Coordinates are right handed with +Y up. Editable meshes retain polygon faces;
ear clipping produces triangles for rendering and picking. Original polygon
edges remain distinguishable from triangulation diagonals. Primitive winding is
outward. Subdivision uses Catmull–Clark interior and open-boundary rules; extrusion
replaces its source cap and connects the boundary with side faces.

Mesh finishing operations are transactional. Explicit triangulation returns the
new face selection; winding reversal preserves face indices. Normal recalculation
propagates orientation across shared edges and uses signed volume to orient closed
components outward; open components retain the side of their first face. Bevel
builds inset faces, edge strips and corner caps for closed convex components with
one segment. It rejects unsupported topology, nonplanar or concave geometry and
collapsed widths, with a bounded convexity check. The app transforms the active
mesh to world space for bevel previews so widths account for object and parent
scale, then restores local coordinates. These are destructive mesh operations.

The scene model separates **objects** from reusable **data blocks**. An object
owns identity, name, local transform, parent, visibility, selectability,
collection links and a typed payload. Mesh payloads reference named mesh and
material data by stable IDs, so multiple objects can instance the same data.
Normal duplication makes independent mesh/material copies; linked duplication
shares them, and either link can later be made single-user. Mesh instances are
the resolved boundary used by render, picking, OBJ/STL exchange and editor code, keeping
those consumers independent of storage layout and non-mesh object types.

Object payloads model mesh, empty, light and camera objects, sketches (a
`Sketch` whose plane lives in the object's space, drawn as an overlay with no
renderable surface), parts (see [CAD parts](#cad-parts)), and a namespaced
custom type with JSON properties for forward-compatible extensions.
Collections form a visibility hierarchy, objects may belong to multiple
collections, and object parent chains compose local transforms into world
transforms. A parent-inverse matrix preserves an object's exact world transform
when it is parented under rotated, nonuniformly scaled geometry. Parent and
collection cycles, dangling references and global ID collisions are rejected by
validation. Data blocks may intentionally outlive their users and can be removed
explicitly with orphan purging, matching the useful parts of Blender's
object/data distinction.

Object transform utilities operate on a staged scene and commit only after all
selected meshes and resulting transforms validate. Apply Scale bakes local scale
into vertices and resets it to one; Apply Rotation and Scale also resets rotation.
Center Origin uses the local mesh bounding-box center. Each operation factors a
coordinate change into the mesh and compensates direct children's parent-inverse
matrices, preserving world geometry throughout the descendant hierarchy without
decomposing shear. Reflected bakes reverse polygon winding. Only edited objects
whose mesh data is shared receive independent mesh data; unedited instances and
material links remain intact, and no-ops allocate no IDs. The app exposes these
commands in Object mode and records one history entry for a changed selection.

Transforms are translation, XYZ Euler rotation in radians and scale. The
viewport camera supports perspective and orthographic projection with the shared
0–1 depth range. Its analytic yaw/pitch basis remains defined at exact
top/bottom views. Picking transforms rays into each object's local coordinates
while preserving world-space hit distances under hierarchy and nonuniform
scaling. A conservative mesh-local bounds test skips triangulation for missed
objects. Bounds are recomputed from the publicly mutable mesh, with a fallback
to triangle testing when loose vertices make the bounds scan more expensive.
The six axis-gizmo handles dispatch the same orthographic view commands as the
command panel and opposite-view shortcuts (`Alt+1/3/7`). Repeating a facing handle reverses
the view when the opposite handle is hidden behind it. Frame All (`Home`) uses
the world bounds of effectively visible mesh instances.

Component picking, box selection and overlays share a lazily built world-space
`SurfaceQuery`. The editor clears it through geometry invalidation, including
visibility changes and undo/redo; camera navigation and selection reuse it.
The query packs leaf ranges and child links into one node variant and tests all
three box axes together, retaining division and the original traversal order.

Materials contain linear RGB base color and emission, metallic weight,
roughness, IOR, a PBR/Glass/Custom shader selection, generated texture coordinates,
five immutable embedded image slots and a custom Metal/WGSL surface function body with its language. The renderer computes smooth corner normals with a 45-degree crease
threshold and transforms them correctly under nonuniform scale. Image mip levels and material buffers feed a common surface evaluator in Preview
and Rendered. Custom code compiles on a background executor before an editor
transaction commits; the renderer caches both entry-point pipelines by source.
Invalid project code uses a reported PBR fallback. There is no node graph.
See [material contracts and limits](MATERIALS.md).

## Polygon modelling and modifiers

Edit-mode operators, UV unwrapping and the modifier stack live in
`supersolid-core` and are described in [Polygon modelling](MODELLING.md).
Meshes carry optional per-corner UV maps, per-vertex weight layers and seam and
sharp edge flags in `Mesh::attributes`; every operator builds its output
through `MeshBuilder`, which interpolates these from recorded provenance, and
every operator is transactional, bounded and returns the new selection.

Mesh objects hold a `modifiers` list next to their mesh and materials. The
stack is pure (`evaluate_modifiers(base, &modifiers)`), and the scene evaluates
it lazily behind `&Scene` with a per-object append-only cache keyed by a hash
of the base mesh, the settings, the evaluation mode and any referenced
objects. `Scene::mesh_instance` and `mesh_instances` return the viewport
evaluation in `MeshInstance::mesh`, so render, picking and export see the
modified surface, while `MeshInstance::base_mesh`, `cage_instance` and
`pick_cage` expose the editable cage for edit-mode tools. Final renders should
use `mesh_instances_for(EvalMode::Render)`. A failing modifier is skipped and
reported through `modifier_issues`; it never panics.

## Sketches and Draw mode

A `Sketch` (`supersolid-core/src/sketch.rs`) is a `SketchPlane` — an origin and two
orthonormal axes in its owner's space — plus `SketchEntity`s: lines, arcs and
circles in plane coordinates, each optionally marked construction. Sketches
hold no kernel types; limits on coordinates and curve count (25,000) keep every
derived structure interactive.

A sketch can also hold relations (`sketch/constraints.rs`): free points,
constraints, dimensions, the part edges its curves follow and the face it was
drawn on. They name curves, and points of curves, by `SketchId`, one id space
per sketch that never reuses an id. The curves stay the authoritative geometry,
so profiles, the kernel, picking and export do not read relations, and a part's
content stamp covers only the plane and the curves: constraining a sketch or
moving a dimension label never regenerates a part. Holes are the exception,
because they are drilled at a sketch's points, so their stamp counts the point
positions too. Sketches saved before ids
existed load without them and save unchanged; `Sketch::adopt` assigns ids and
turns corners that merely matched into `Coincident` constraints when such a
sketch is first edited. References to missing curves are dropped on load, with
a note, rather than failing the file.

Profiles come from a planar arrangement (`sketch/arrangement.rs`), evaluated
in `f64`: curves are split wherever they cross, touch or overlap, coincident
vertices merge within `SKETCH_TOLERANCE`, and the planar graph is walked for
its minimal faces. Every bounded face is a `Profile`, and curves nested inside
one become its holes — two overlapping rectangles give three regions, a circle
in a rectangle gives a ring and a disc, as CAD sketchers present them.
Construction curves never enter the arrangement. CAD features consume profiles
through region picks (interior points), never through region indices, so picks
survive edits.

Draw mode (`crates/supersolid-app/src/sketch/`) keeps the scene as the single source
of truth. A `DrawSession` holds only the edited object's id (created with the
first curve, so leaving an unused session changes nothing), its plane, and
transient tool, snap, numeric-entry and drag state. Every completed operation —
a segment, a rectangle, a trim, a drag — edits the sketch object and records
one history checkpoint, so undo works while drawing and finishing never
discards work. Derived data (`analysis.rs`: profiles, snap targets, display
polylines) is rebuilt only when the sketch changes; overlays cache world-space
polylines per edit and only project them each paint, in every render mode.
`plane.rs` chooses the plane for a new sketch (the planar face under the
pointer, snapped to the kernel's exact face plane on parts, else the
orthographic view plane, else the ground) and eases the camera to face it;
`snap.rs` resolves point snaps, inference lines and the adaptive grid in plane
coordinates. Sketch edits propagate to linked part features inside the same
undo step (see [associativity](#timeline-feature-editing-and-associativity)).

## CAD parts

A **part** is an object whose payload is `ObjectData::Part { part, mesh,
materials }`. `part` names a `PartData` block in `Scene::parts`: an ordered,
editable feature history with stable feature ids, per-feature suppression and a
rollback marker. Features are a serde-tagged enum of plain parameter structs —
`Primitive` (box, cylinder, sphere, cone, torus with a placement), `Extrude` and
`Revolve` (each embedding the sketch it consumes, region picks as interior
points, and a Join/Cut/Intersect/New body operation), `Combine` (tool bodies with
their own nested histories and a part-space transform), `PushPull` (a persistent
`FaceRef`), `Chamfer` (`EdgeRef`s) and `BaseBody` (a converted mesh or an
embedded STEP document). A feature can record the object it came from in
`source`. No kernel types appear in `supersolid-core`.

`part/kinds.rs` adds `Fillet`, `Shell`, `Hole`, `Pattern`, `Mirror` and `Plane`,
and two extents for extrusions, `ThroughAll` and `ToPlane`. These are the file
format and its rules only. The kernel does not build them yet: `connect.rs` in
`supersolid-cad` answers each with a plain error, the rest of the part still
builds, and nothing in the editor creates them.

Features refer to each other by id. A `PlaneRef` is the flat end of an extrusion
(`Cap`), the flat side one line of its sketch made (`Side`), any flat `Face`
found by a point on it, or a `Plane` feature. Extrusions, revolves and holes
carry one in `on` when their sketch follows something in the part. Patterns and
mirrors list the features they repeat. A reference to a feature that is gone is
an issue at regeneration, never a load error. Whoever copies features into
another history must keep these pointing at the right ones: `renumber_features`
assigns new ids and moves the references with them, and `remap_feature_ids`
moves references alone.

`FeatureField` (`part/fields.rs`) names every number a feature holds, with
`value` and `set` in the units people type: metres, degrees and plain counts.
`FieldKey` is its name in a file, such as `radius` or `spacing.0`, and must
never change. `Feature::expressions` maps those keys to formulas. The number in
the feature stays authoritative and formulas are left out of the stamp, so a
part opens and regenerates without evaluating anything. `set` drops the formula
of the value it changes, so a typed or dragged number is not undone the next
time formulas are worked out.

Kernel face and edge ids do not survive edits, so references are geometric:
a `FaceRef` is a point on the face and its outward normal, resolved at
regeneration to the face with a matching normal that lies nearest in its own
plane (offsets along the normal weigh less, so a face moved by an earlier
feature is still found). `supersolid_cad::face_ref_from_pick` builds one from a
viewport pick on the cached tessellation without the kernel. An `EdgeRef` is an
edge's end points and its shape: a line, an arc, a whole rim or another curve.
Chamfers take straight edges only.

`mesh` is the cached tessellation of the last regeneration: an ordinary
`MeshData` block, so rendering, picking, measurements and OBJ/STL export use
parts through `MeshInstance` unchanged. Polygon tools never reach it:
`Scene::object_mesh_mut` returns `None` for parts, transform baking refuses them,
and the editor answers component commands with “Convert to mesh to edit
polygons”. `PartData::stamp` is an FNV-1a hash of the canonical JSON of the
features' geometry (`FeatureGeometry`: ids, suppression and parameters,
recursively through combine tools — never names or sources), the rollback
marker and tessellation quality, so renaming or relinking never forces a
regeneration. `evaluated` records which stamp produced the cache and the
feature issues it reported; issues flagged `warning` mean the feature applied
approximately rather than failed. It also records the `KERNEL_VERSION` that
built it. A result with issues from an older kernel does not count as evaluated,
so a feature that failed is tried again once a newer kernel might build it, and
a result without issues is kept. Raise the version whenever the kernel learns to
build something it used to refuse. A regeneration that produces nothing (worker
failure, or a tessellation the scene rejects) is recorded only in the
session-only `failed` field: it stops resubmission, keeps the older cache, is
never saved, and reopening the file retries. Editing helpers restamp; loading
recomputes every stamp, so a hand-edited file can never pass off a stale
cache. Validation rejects a part cache that is also an editable mesh's data or
another part's cache. Undo restores whole scenes including caches, and the
stamp check requests regeneration when needed.

### Kernel layer (`supersolid-cad`)

truck is pinned to its crates.io releases (`truck-modeling`/`-topology`/
`-polymesh` 0.6.0, `-shapeops` 0.4.0, `-meshalgo` 0.4.0 vendored without its
`vtk` default and with a lighter division of faces, `-stepio` 0.3.0). It works
in cgmath `f64`; conversion to glam happens at the crate boundary.

Documents store metres and the kernel works in millimetres. truck compares
lengths against an absolute 1e-6, so a 2 mm hole fails in metres and is far
from that limit in millimetres. `units.rs` converts sketches, features,
references and meshes where they are read and results where they leave; feature
hashes are taken from the unscaled document. Lengths in messages are written
as `{len:0.0123}`, in metres, for the app to show in the document's unit.

Features evaluate in order against the body
built so far. A failing feature becomes a `FeatureIssue` (which feature, why,
what to try) and is skipped, so the rest of the history still regenerates.
Bodies after each feature are memoized per part by a hash chain over the
feature prefix (names excluded), so editing the last feature re-evaluates only
that feature.

Sketch regions come from `Sketch::profiles`, the planar arrangement. Features
pick regions by interior points (each point selects the region containing it);
no picks means the outermost regions with their holes. Adjacent picks are
merged in 2D (shared boundary pieces cancel) so they extrude as one solid.
Hole winding is normalized before `try_attach_plane`, faces are oriented
before sweeping, profiles touching a revolve axis use `builder::cone` so poles
close without degenerate faces, and every new solid is oriented outward by its
tessellated volume.

`analytic.rs` recovers the exact plane, cylinder, cone, sphere or torus behind
any truck surface, and the line or arc behind a curve, and makes surfaces back
from them. `brep.rs` opens a solid as indexed lists of vertices, edges and
faces, for features that change a body locally, and closes it again with
checks. Round faces start 18° from the axes of what they are drawn on, because
truck struggles where a seam lies in a plane of symmetry.

truck traces a cut by asking both surfaces for the parameters nearest to a
point, thousands of times per face. `trace.rs` hands it surfaces that answer
with formulas for planes and turned lines, which is most of what parts are made
of, and curves that never fail to answer. truck solves for the corners of a cut
to within 1e-6. They are then moved to where their faces meet exactly, with the
lines and arcs that end there, or the next cut would find them off their faces
on parts of several metres.

truck's booleans need a guard layer, measured during the dependency audit:

- **Tolerance** for intersection tracing scales with part size and the
  smallest construction radius, clamped above truck's hard 1e-6 limit.
- **Bounding boxes** short-circuit disjoint operands (truck returns an empty
  subtraction for them). Nested operands are classified from meshes first —
  a tool strictly inside becomes a void, an enclosing tool is a clear error —
  because truck panics or silently returns an operand unchanged there.
- **Flush sketch features**: an extrusion cap lying on a body face is
  extended by a sliver only where probes prove it changes nothing (empty space
  beyond a cut's cap, material beyond a join's), so pockets, through cuts and
  bosses sketched on faces are exact.
- **Retries**: finer tracing tolerances, then a round body turned about its
  own axis, which moves its seams and nothing else (bores of one size that
  cross touch in two points, and truck only gets past those along a seam), and
  last the tool inflated by a tiny overshoot about its centre so coplanar or flush faces separate. That result
  is approximate, so the feature gets a `warning` issue stating how far the
  tool was enlarged.
- **Validation** of every result: closed shells, plausible volume, probe
  points just inside the tool (they must leave a cut and stay in a join), and
  per-face checks that material lies behind each face and not in front (truck
  can keep a zero-thickness lid over a flush-capped hole). Ray queries use a
  bounding volume hierarchy and the face check probes at most 256 faces inside
  the tool's bounds, so validation stays far cheaper than truck's boolean
  (15 ms over 39k triangles).
- **Lumps**: tools with several separate lumps are applied one at a time.
- **Transforms** of boolean results can loop forever in truck, so
  intersection curves are baked first on a deep copy: straight and circular
  ones become exact lines and arcs, others sampled B-splines.
- All kernel calls run under `catch_unwind`; aborts and hangs are handled by
  the worker process below. `is_geometric_consistent` is never called (it can
  overflow the stack on revolved surfaces).

Push/pull tries, in order: the polyhedral path (every face planar, every edge
straight: the face's vertices move to the nearest point on the moved plane and
their other incident planes, rejecting collapses), sliding the face
(`slide.rs`: faces whose neighbours all run along the normal, whose walls grow
or shrink, with a step where a neighbour lies in the same plane), the prism path
(bodies that are extrusions along the face normal, such as drilled plates,
re-extruded from their base face), and finally an overlapping join or cut with
the extruded face. Two sketch lines in a row stay two sides, so half of a side
can be moved.

Chamfers support straight convex edges between planar faces that end at convex
corners. `chamfer.rs` cuts them into the faces beside the edge: every chamfer is
a plane that trims the edges it crosses, so chamfers that meet at a corner are
mitred exactly. Cutting them one after the other with booleans failed at random
there, because each tool touches the face the last one left in a point. Where
something else reaches into the slice, such as a hole near the edge, the chamfer
is a boolean cut with a triangular wedge whose sides overshoot outside the body,
so that no face is coplanar with an existing one. That is refused for edges that
share a corner.

Meshes become parts through `BaseBody::Mesh`: closed, consistently oriented
manifold meshes only (`check_closed_manifold` explains failures before any
kernel work). Coplanar neighbouring polygons merge into one B-rep face, possibly
with holes; non-planar polygons are triangulated; vertices are snapped onto all
incident face planes so faces are exactly planar for truck. Parts become meshes
by baking: hole-free planar faces become single n-gons, curved faces stay
triangles, and vertices are welded so polygon tools see one connected surface.

STEP export bakes intersection curves (truck-stepio 0.3 writes raw boolean
results that do not read back), applies object world transforms, gives revolved
faces the sense their surface has when read back (truck writes the opposite one,
and mirroring turns it round again), writes round faces that were scaled
unevenly as rational splines because STEP has no other form for them, and writes
a fixed header timestamp, so output is deterministic. Import reads the length unit from the parsed unit entities (the
unit `GLOBAL_UNIT_ASSIGNED_CONTEXT` assigns, with `SI_UNIT` prefixes and
`CONVERSION_BASED_UNIT` factors evaluated — never from names in the file),
keeps the document as a
`BaseBody::Step` and regenerates from it; imported geometry renders and exports
but cannot take part in booleans yet. `imported.rs` turns the curves and surfaces
of a file into the kernel's own, exact ones where they are planes, cylinders,
cones, spheres or tori, so imported and modelled bodies share the tessellation
below. Faces it cannot read are counted and reported on the part.

### Tessellation and display

Each B-rep face is tessellated with a chord tolerance relative to the part's
size, and each curve and face by its own radius so a facet turns at most 6–22°
depending on `TessellationQuality`, within a 1.5 million triangle budget. Edges
are divided once for both faces beside them, so meshes are closed by
construction. `facets.rs` lays each face flat and triangulates its outline: a
cylinder wall has two triangles per step and no rows along it. Where straight
pieces of an outline cross because two curves come close, those edges are divided
more finely. Curves that really cross by less than the kernel's tolerance get a
corner where they do, and the face a fold too small to see. truck's own
tessellator handles the few faces this cannot lay flat, between the same points.
Afterwards points that are one in single precision merge and triangles without
area are taken out in a way that keeps the mesh closed. What is still open is
counted, and the part gets an issue that its surface has gaps.

B-rep faces on one analytic surface, such as the patches truck uses for a
cylinder side, share a face group and vertices, hiding the seam. Groups that
meet at a crease keep separate vertices, so the renderer's normal smoothing
(which averages over shared vertices) gives a crisp edge there. Groups that run
into each other within about 2°, such as a rounded corner and the flat side
beside it, stay separate faces to pick but share vertices.

`Mesh::groups` (optional, one entry per polygon, omitted from older files)
carries the face group. Picking a polygon resolves to its group;
`RegenResult::faces` describes each group (planar or curved, B-rep face indices,
a point and normal, area). `Mesh::display_edges` omits edges shared only by
polygons of one group; the renderer uses the same rule for `edge_bits`, so
Wireframe, edit overlays and selection highlights show B-rep edges, never
tessellation diagonals. Ungrouped meshes keep exactly their previous edges, and
the geometry-preparation oracle checks both.

`MeshAttributes::corner_normals` can hold the exact surface normal at each face
corner, packed into two 16-bit numbers. It belongs to one tessellation, so every
polygon edit and conversion drops it, and a mesh without it derives its normals
as before. Nothing writes or draws these yet.

The protocol also has room for what editing needs to know about a result:
`FaceInfo::shape` (the exact surface), `RegenResult::edges` (each edge with the
faces it joins, whether it is convex, concave or tangent, and points along it),
`planes` (where each plane feature ended up) and `limits` (the largest value a
feature could take). `Request::Measure` asks for volume, area and centre of mass.
All are optional in the JSON. The worker leaves the first four empty and answers
the last with an error until the kernel supplies them.

### Worker process

Kernel calls can panic, abort the process (stack overflow) or loop forever, so
the editor never runs them in-process. `CadHost` (in `supersolid-cad`) owns a
`supersolid --cad-worker` child process — the same executable, branching before the
updater or any window starts — and talks to it with length-prefixed JSON frames
behind an 8-byte magic, so stray text a dependency prints on stdout is skipped.
One request runs at a time on the host thread; queued regenerations of the same
part are coalesced. The worker reports progress before each feature
(regenerations, bakes and exports alike). If no progress arrives within the
per-feature timeout (20 s), or the worker exits or sends a reply that cannot
be decoded, the host kills it, reports the restart, and retries the
regeneration with the last reported feature marked as skipped (up to three
times), so the rest of the part still appears with a clear issue; bakes and
exports of that part version skip the same features. If the whole request
exceeds 120 s, no single feature is blamed. Replies have NaN and infinities
replaced before encoding (JSON would carry them as `null`), parts are
validated before they are sent, and the host never kills or waits on the
worker while holding the lock shutdown needs. The worker's
own stdin reader exits the process as soon as the editor's pipe closes, even
mid-computation, and `Studio::shutdown_cad` kills it from the app-quit hook.
`WorkerMode::InProcess` runs the same request handler without isolation for
tests.

Callers that do not care where the kernel runs use the `CadBackend` trait
(`submit`, `regenerate`, `pending`, `shutdown`) and `default_backend(sink)`,
which is the process host natively and `InProcessHost` in the browser, where
there are no processes or threads. `InProcessHost` runs the same protocol and
handler in the calling thread, one job per scheduled task (`setTimeout(0)` in
the browser), coalescing queued regenerations of a part. It has no isolation:
a kernel panic ends the WebAssembly instance, a hang freezes the page, and
the per-feature timeout cannot apply. [WEB.md](WEB.md) covers the limits and
the Web Worker that would restore isolation.

In the editor (`crates/supersolid-app/src/cad.rs`), every geometry invalidation calls
`sync_parts`, which submits each part whose cache is stale and not already
requested. Results arrive through an async channel and are installed with
`Scene::set_part_tessellation`, which drops stale stamps. Nothing waits on the
UI thread; the status line reports regeneration results and issues.

The startup and New project scene (`crates/supersolid-app/src/startup.rs`) puts
polygon meshes beside a bracket part whose history is built from sketches, and
selects the part so its timeline shows. Its part arrives without a cache, like
a hand-made file, so launch submits it at once; the first render request waits
until the CAD host is idle (at most 1.5 s), so the first presented frame is the
complete scene rather than one the part pops into. A unit test regenerates the
bracket in-process and requires no issues, warnings included, and the native
smoke test checks the launched scene.

### Timeline, feature editing and associativity

`crates/supersolid-app/src/timeline/` owns the history workflow; its views are
`ui/timeline.rs` (the dock) and `ui/feature_inspector.rs` (the Part section).

- **State.** `TimelineState` lives in `PanelState`: the selected feature as a
  `(part object, feature id)` pair, the context menu, the rollback marker drag
  and the chip strip's scroll handle. It never enters the document. The
  selection is resolved against the scene on every read, so undo, redo or a
  deletion can never leave it dangling; selecting objects clears it.
- **Edits.** `TimelineCommand` (`Command::Timeline`) covers selection, rollback,
  suppress, delete, rename and per-kind settings. Each edit clones the part,
  applies a pure function (`delete_feature`, `set_marker`, `toggle_suppress`,
  `params::set`, …), validates, then records one checkpoint and restamps;
  renames keep the stamp because names never change geometry. Feature values are
  `Field::Feature(FeatureField)`, so typing, Tab order and scrubbing reuse the
  inspector field machinery: a scrub commits each step without history and
  checkpoints once on release, and a marker drag does the same.
- **Live regeneration.** Every step restamps the part and invalidates geometry;
  `CadHost` keeps at most one queued regeneration per part (newer requests
  replace older ones) and stale stamps are dropped on arrival, so scrubbing never
  builds a backlog — the worker always moves to the latest value.
- **Associativity** (`timeline/links.rs`). `Feature::source` names the sketch
  object; the feature embeds its own copy in part space. After each committed
  sketch edit (`edit_active_sketch`, the end of a curve drag) and when Draw
  finishes, `propagate` rewrites the copy of every linked feature — recursing
  into combine tools with their transforms — then validates and restamps only
  parts that changed. If the copy's plane equals the source plane mapped by
  `part_world⁻¹ · sketch_world`, the new copy is that mapping (uniform scale
  scales the curves); otherwise the objects moved apart since linking, so the
  copy keeps its plane and takes the curves in plane coordinates. Region picks
  are remapped by sampled overlap: a pick is kept bit-for-bit while its region
  still best matches the old one, else moved inside the best-overlapping new
  region. Propagation happens inside the sketch edit's undo step, so history
  snapshots always hold a sketch together with the parts that follow it.
- **Edit sketch** re-materializes a deleted source from the embedded copy as a
  hidden sketch placed on the part, or re-places a hidden source whose part
  moved, in one checkpoint, then opens Draw on it. Draw shows the sketch it
  edits whatever its visibility, so hidden sources stay hidden and no visibility
  toggles enter history. Finishing returns to the part and feature.
- **Dock arbitration.** `ui::slots::viewport_dock` shows one occupant: the Draw
  toolbar while sketching, then an active CAD tool's HUD, then the timeline
  whenever a part is active.

### Direct modelling tools

`crates/supersolid-app/src/cad_tools/` holds Extrude, Revolve, Push/Pull, part edit
mode with Chamfer, and the adjust-last-operation panel. Hooks in shared code are
single calls: `cad_tool_key`, `cad_tool_mouse_down|move|up` (viewport and window
input, before the generic handlers), `cad_tool_before_command` (in
`Studio::execute`, after Draw's), `cad_tool_overlay` / `overlay::paint` (the
viewport canvas), `cad_tool_hud` and `adjust_panel` (the reserved slots), and
`cad_tool_hints` / `cad_tool_summary` (the status bar).

- **Ghosts, not kernel calls, during drags.** `geometry.rs` is pure: closest
  point between the pointer ray and the drag axis (clamped to a reach scaled
  to the scene for near-parallel rays), adaptive snapping, and `Prism`/`Lathe`
  ghosts cached per pick (each frame only offsets cached base points and
  projects them). Regions with holes are triangulated by an earcut port
  (`earcut.rs`, hole bridging, never overlapping fallback fans). Front faces of
  a ghost are filled as one non-zero path, so overlaps tint once.
- **Display-only kernel previews.** On release (or after typing settles)
  Extrude and Revolve build the candidate part from the current document and
  send it to the worker under a reserved job id (`preview_job`, above
  `PREVIEW_JOBS`), so it never replaces the document's own regeneration
  entry. The outcome (`PreviewOutcome`) is composed into the render snapshot
  only (`render_scene`); the document, its history and every edit made while
  the tool is open stay untouched. Commit rebuilds the feature on the current
  document as one checkpoint and installs the preview's tessellation when it
  matches; cancel just drops the preview. New/Open/Import, Draw and other tools
  end the running tool first (`reset_cad_tools`, `cancel_cad_tool`). Push/Pull
  and Chamfer commit on release/click from ghost previews. Until a committed
  part's final stamp is evaluated, every ghost of that commit stays
  (`PendingGhost`), so geometry never snaps back.
- **Features.** New features go in at `timeline::marker` (keeping the marker
  after them) via `insert_feature`, carry `source` for sketch features, and map
  sketches into part space with `timeline::links::map_sketch`, exactly as
  associativity does. Join/Cut inference finds a part face coplanar with the
  sketch that contains the picked regions (`find_coplanar_face`) and compares
  the extrusion direction with its outward normal.
- **Part edit mode** is component mode with a part active (`part_editing`).
  Selections are stored as `FaceRef`s and end-point/mid-point edge references
  in part space and re-resolved once per scene revision (cached, one pass over
  the triangles). Hovers carry the scene revision they were picked at and
  expire with it, since undo or regeneration renumbers groups and edges. Face
  hovers pick through a bounding volume hierarchy built once per revision
  (`pick.rs`, only the edited part in part edit, occlusion through the shared
  visibility query). B-rep edges come from the tessellation after welding
  positions (`geometry::weld`): part tessellations repeat edge points per face
  group. Sketch planes on part faces snap to the face group's exact plane
  from the last regeneration's `FaceInfo` when it matches the fitted one.
- **Adjust panel.** `LastOperation` records what was committed; panel fields
  are `Field::CadAdjust`, read and written through `timeline::params`, and
  amend the feature without a checkpoint (so undo removes the operation whole);
  scrubs skip the usual release checkpoint. It records `History::version()` at
  commit and hides once anything else changes history (an inspector edit, undo,
  another tool), as well as on other commands and selection clicks. Flip
  re-infers an inferred Join/Cut from the new direction.

## Interaction and scheduling

`Studio` owns the mutable `Scene`, current selection, command/field state and
document history. A drag starts from an immutable original object and applies
pointer or typed deltas against that original, avoiding incremental numerical
drift. Commit validates the edited scene and creates one undo checkpoint;
cancellation restores the original object.

The pure numeric parser carries distance and angle dimensions through arithmetic,
supports parentheses and scientific notation, and rejects incompatible units or
non-finite results. Distances use metres (`m`, `cm`, `mm`, `in`, `ft`); angles default
to degrees and accept `deg` or `rad`; scale stays unitless. A sole trailing unit
can qualify a whole scalar expression, including `1/8in`. Invalid inspector
input remains active; changed values produce one undo checkpoint. Modal previews
retain their immutable starting scene and cannot commit unfinished expressions.

Inspector field edit text uses the full numeric value rather than the rounded
display string. The shared single-line entry helper handles clipboard insertion,
whole-text selection and deletion for both fields and modal expressions. Copy
preserves the active expression; paste validates every character and the 128-byte
budget before replacing or appending text, so rejected input changes nothing.
`Tab` commits a valid inspector edit and advances within its transform, surface,
render or preview group; `Shift+Tab` reverses direction. Navigation skips controls
hidden by shader, texture or viewport state, scrolls the next field into view and
stops on invalid input. These keys retain their ordinary editor commands outside
text entry.

Inspector dimensions use the mesh's local bounding box multiplied by absolute
object scale, excluding rotation and parent transforms. Setting one dimension
preserves the sign of that scale axis and rejects flat or unsupported extents.
A cache keyed by selected object stores the dimension vector until geometry
invalidation. World measurements (`Shift+M`) instead use exact transformed
selection bounds and selected world edge lengths. Their separate cache is keyed
by object/component selection and edit mode and cleared by geometry invalidation;
camera updates and progressive frame presentation reuse it. The GPUI overlay
draws guides and up to 12 edge labels while summing all selected edges. It is
independent of the render film, export output, document and undo history.

GPUI submits pending changes at the end of the current input/effect cycle.
Geometry edits refresh a shared `Arc<Scene>` snapshot; camera/world updates reuse
the geometry snapshot. The render worker has one pending request slot: new input
replaces obsolete pending work instead of building an unbounded queue. Completed
frames wake GPUI through a bounded async notification channel. Layout and display
scale changes trigger resizing directly. There is no periodic polling delay or
idle render timer. The event loop does not wait for GPU completion and can present
the most recently completed surface while a newer request is rendering.

A separate denoising worker owns a persistent OIDN device and a bounded latest-snapshot
mailbox. Generation guards reject stale clean frames; completion wakes GPUI even
when the path tracer has reached its sample cap. Denoised display uses immutable
RGBA images on all platforms.

The worker owns its `Renderer` and renders one sample per call. Static modes stop
after one frame, including Material Preview; Rendered continues to the sample cap and
then sleep until another request arrives. PNG export uses a separate renderer
and immutable scene snapshot, so export does not replace the interactive film.
Export still shares the physical GPU and can reduce viewport throughput.

## Editor appearance

The workspace chrome lives in `crates/supersolid-app/src/ui/`. `tokens` holds the
spacing, radius, control-height, type and motion scales; `assets` embeds the
Lucide-based SVG icons and the Inter font; `components` builds every control from
those tokens. Shell regions (`titlebar`, `hud`, `outliner`, `inspector`,
`statusbar`) and `overlays` compose components and never use literal colors.
`modes` lists the title bar's workspace modes as data, and `slots` provides the
reserved viewport dock and adjust-last-operation hooks that features fill;
`timeline` and `feature_inspector` render the part history workflow.

Values a user cannot edit never borrow an input's look: counts and derived
figures are `stat_tile`s (the part summary, mesh geometry and sketch
inspector share them) or `readonly_row`s with plain text, while
`disabled_field_row` is reserved for inputs that are temporarily unavailable.
Commands that cannot run stay listed in the palette, dimmed, with the reason
(`Studio::command_unavailable`) instead of disappearing. GPUI 0.2 measured
no-wrap text once and cached that unconstrained size, so `text_ellipsis` only
worked when a text's width is known before layout; text in content-sized rows
(the status bar, the feature inspector's sketch link) is shortened with
`components::fit_text`, which truncates with the font's real metrics. This has
not been re-checked since the move to GPUI 0.3.

The app's `theme` module defines semantic color tokens (surfaces, lines, ink tiers,
accent, status and axis colors) and five built-in presets that map onto them.
The theme picker previews a candidate without changing the saved choice. Escape,
clicking outside, or opening another editor command discards the preview; click or
Return commits it. Theme changes notify GPUI without invalidating the renderer or
mutating the scene, dirty state, or undo history. Axis identities and material
swatches retain their scene meaning across themes.

The selected stable theme ID is saved atomically to `supersolid/color-theme` beneath
macOS's `~/Library/Application Support`, Windows's `%APPDATA%`, or Linux's
`$XDG_CONFIG_HOME` (falling back to `~/.config`). Missing or unknown IDs use Supersolid
Dark. I/O failures retain the usable session theme and report through the status
bar. Native smoke tests use a preference file inside their output directory.

## GPU pipeline and surface ownership

A public `Renderer` selects wgpu by default on every platform (Metal, DirectX
12, Vulkan, or WebGPU in the browser). The legacy native Metal renderer is still
selectable on macOS but receives no new features. The application passes its selected backend to both
the viewport worker and independent export workers. `RenderSettings`, geometry
fingerprints, uniforms, BVH construction, bounded HDR decoding and built-in HDR
rigs are shared across implementations. WGSL ports preserve the Metal shader
algorithms; shader tests validate layouts and translate all kernels to native
SPIR-V, MSL and HLSL.

```mermaid
flowchart LR
    Editor[GPUI edits] --> Snapshot[Scene snapshot + view settings]
    Snapshot --> Worker[Render worker]
    Worker --> BVH[CPU binned-SAH BVH + GPU buffers]
    BVH --> Trace[Rendered: GPU path sample]
    BVH --> Preview[Material Preview: deterministic IBL]
    Environment[Cached HDR diffuse + GGX roughness slices + BRDF] --> Preview
    Trace --> Film[Linear float accumulation]
    Film --> Display[Exposure + tone curve + sRGB film]
    Film --> Denoise[OIDN HDR snapshot + albedo + normal]
    Denoise --> Clean[Immutable denoised RGBA display]
    Preview --> Display
    Display --> NV12[Metal RGBA to NV12 conversion]
    NV12 --> Surface[IOSurface-backed CVPixelBuffer]
    Surface --> GPUI[GPUI compositor]
    Display --> Readback[wgpu: immutable RGBA readback]
    Readback --> Upload[Worker BGRA image + GPUI texture upload]
    Upload --> GPUI
    Clean --> Upload
    Display --> Export[Explicit RGB readback for PNG]
```

GPU geometry buffers and accumulation persist across samples. A scene revision
causes validation and a geometry fingerprint check; unchanged geometry avoids
BVH rebuild and upload. During a rebuild, linked mesh instances share mesh-space
triangulation, generated coordinates, crease normals and polygon-edge flags.
Incident triangle corners use contiguous storage. Transforms and materials are
applied per object; shared preparation is released before building the BVH.
Native Metal Material Preview uses a cached primitive acceleration
structure on devices supporting Metal ray tracing, and software BVH traversal on
other devices and all wgpu backends. Its primary, antialiasing, nearest-hit contact AO and selection
rays keep the same sampling and lighting calculations. The structure references
the world-space triangle buffer with explicit vertex indices, preserving material
and object IDs; it is built lazily and reused throughout camera navigation.
Rendered retains its existing software traversal and estimator. Film identity includes camera, dimensions, world and
render settings. A lighting or view change resets accumulation. Raising the
sample target resumes the existing film. Selection/grid state affects only the
modes which display those overlays. A frame at its sample cap is reused. Material
Preview has a separate cache identity that ignores path-tracing targets and
unused scene-world settings. Preview-only lighting never resets Rendered.

Preview uses cached HDR textures for diffuse irradiance and filtered specular
reflections, with a split-sum BRDF lookup and bounded contact AO. Environment
baking happens on the render worker only when a new light is selected. Custom
HDR files are validated on a background executor before applying them; request
identity guards reject stale completions after selecting another environment.

For native Metal, GPUI's macOS surface compositor (0.2.2 and 0.3.0 alike) accepts only full-range bi-planar NV12. Supersolid therefore
converts its RGB film to full-range BT.601 NV12 on the GPU and obtains output
planes from a CoreVideo pixel-buffer pool. Normal display performs no CPU pixel
copy. PNG export reads the RGB film, avoiding display chroma subsampling.

wgpu copies each completed display film into an aligned reusable staging buffer
and publishes tightly packed immutable RGBA pixels. The worker prepares BGRA
pixels for GPUI's image API, and the UI removes previous image allocations from
its texture atlas when adopting a newer frame. There is a readback and upload per
frame; rendering and conversion remain off the UI event loop. A retained portable
frame owns its pixels even after resize or renderer destruction.

A published native `Frame` retains an immutable pixel buffer. The renderer completes
GPU writes before publishing it and never overwrites a retained surface. Metal
texture wrappers stay alive until their command completes. CoreVideo can recycle
storage only after all consumers release it. These rules justify sending a
completed frame between the worker and GPUI threads.

Detailed BSDF, estimator, BVH and display behavior lives in the
[renderer documentation](../crates/supersolid-render/README.md).

## Documents and undo

The `.supersolid` format is versioned JSON with `format`, `version` and `scene` fields.
Version 5 adds the document's `units`, its named `parameters`, a `section` view
and the feature kinds and fields described under [CAD parts](#cad-parts).
Version-4 files open unchanged and keep their stamps, so only parts that had
issues regenerate. A file without `units` was made in metres and stays that way.
A document that uses none of this saves the same scene as before.
Version 4 adds CAD part data blocks (`parts`) and part objects; version-3 files
migrate by gaining an empty part list, and files from a newer Supersolid are refused
with a clear message. Version 3 stores shader settings, custom code and embedded texture images alongside
the object graph, reusable mesh/material data blocks,
collections, typed object payloads, camera, world and render preferences.
Version-1 files are migrated on load into independent mesh/material data blocks;
version-1 and version-2 materials receive PBR defaults and empty image slots;
older files without render preferences receive defaults. Selection, active
tool, viewport shading mode and preview environment controls are session state.

Load checks finite values, camera/material ranges, unique IDs, polygon indices,
triangulability and aggregate geometry limits before replacing the current scene.
Sketch constraints, dimensions and projections that name missing curves do not
make a file unreadable: they are removed, and `Scene::load_with_notes` and
`Scene::from_bytes_with_notes` say how many. The app shows that in its status
line, `solid` in its notes and the browser tools in their reply, because the
next save makes the repair permanent.
Save validates first, writes and syncs a temporary file beside the destination,
then renames it atomically. A failed write leaves the previous document intact.
The app asks before discarding a dirty document on new/open/close.

`app/document.rs` holds the rules for replacing and losing documents. `mark_edited`
is the one way to record an edit: it sets `dirty` and counts the edit, so a save
clears `dirty` only if nothing changed while it ran. The render generation is no
measure of that, because camera moves, playback and finished parts bump it too.
The project epoch changes with the document, and dialogs, saves and imports check
it before they use their result. An import merges into the scene as it is when the
file has been read, after any running drag or tool has ended (`holds_earlier_scene`).
It takes the selection only if nobody is working on it (`selection_in_use`).

History stores up to 64 whole-scene checkpoints and trims older snapshots using
an estimated 256 MiB geometry budget. Shared mesh data is counted once per scene
rather than once per object instance. At least one transaction is retained even
if its single scene exceeds that budget. A new edit clears the redo branch. This
is a straightforward initial transaction model; large-scene editing would
benefit from operation-level history and copy-on-write data blocks. The section
view is saved with a document but is not an edit: undo and redo keep whichever
one is showing.

OBJ is a geometry interchange path, not a project format. Import handles polygon
faces, positive/negative indices, common `v/vt/vn` syntax and line continuations;
groups become one editable object. Each `usemtl` group becomes a material
slot, in first-use order. When a file is imported from disk, `.mtl` libraries
beside it (never outside its folder) set base color from `Kd`, specular weight
and tint from `Ks`, roughness from `Ns` and opacity from `d` or `Tr`, as
Blender's importer maps them; byte imports create one default material per
name. Supplied UVs and normals are not retained. Export bakes object
transforms, reverses winding for reflections and writes a `usemtl` line for
each run of faces with the same slot material; it does not write a `.mtl`. It
covers visible objects, like the other formats, or a selection of them.

Real files hold faces that are no use as geometry: slivers without area,
repeated corners, polygons that cross themselves and, in OBJ, faces with one or
two corners. OBJ and STL import leave those out, as glTF import does, and report
how many in the import's notes; such faces fail a file only when no usable one is
left. Corners repeated in a row are merged first. A line that cannot be read, or
a corner that names a missing vertex, still fails the whole file.

STL is a unitless triangle exchange path. The app asks for millimetres,
centimetres, metres or inches before import/export; core APIs take an explicit
positive finite metres-per-unit factor. Import multiplies file coordinates by
that factor, and export divides world coordinates by it. Neither direction
remaps axes: Supersolid's right-handed +Y-up coordinates are preserved. Materials and
vendor color attributes are omitted. Supplied facet normals are not read:
geometry winding determines editable normals.

The STL reader supports binary and ASCII, including multiple ASCII solids and
LF, CRLF or CR line endings. Exact binary record length and count take precedence
over a `solid` header. The reader rejects truncated records, trailing binary
data, malformed facets and out-of-range converted geometry. Exact
coordinate deduplication canonicalizes signed zero without proximity welding.
File reads are bounded at 256 MiB; a mesh allows at most two million vertices and
triangles. OBJ and STL share import capacity checks for objects, meshes,
materials, aggregate geometry and reserved IDs before insertion.

Binary STL export triangulates polygons with the existing ear clipper, includes
each instance's world transform, reverses reflected winding and recomputes facet
normals from the encoded vertices. The optional object selection intersects
effective object, parent and collection visibility; locked visible objects remain
exportable. The writer counts every instance before allocating output, rejects
more than two million triangles and checks coordinate overflow or collapsed
triangles after conversion to STL floats. Empty scopes fail without touching the
destination. A same-directory temporary file and atomic rename protect existing
exports. Import and export run on background executors with the document/snapshot
guards used by the other exchange paths.

3MF is the export for slicers (`threemf::encode`, `solid export part.3mf`). It
always means millimetres with Z up, and holds each solid once with its name and
material colours: linked copies become build items of one object, and objects
parented to the same empty become components. Rotation and scale are applied to
the corners and only the position is left to the build item. Coordinates are
whole steps of 0.00001 mm, so corners of neighbouring part faces join exactly
and the same scene always gives the same bytes. Open edges are reported, never
refused. `print_check::check` reads that same mesh and looks for open edges,
separate pieces, sealed hollows, thin walls, overhangs, a small footprint, a
size the printer cannot take and a size that suggests the wrong unit. It
returns a message and a place in the scene for each. Material is counted along
a ray, so solids that overlap are as thick as both, and an inside-out piece is a
sealed hollow only when a solid surrounds it.

## Units and formulas

Geometry is metres and radians everywhere. Units exist where text comes in or
goes out:

- `units` formats lengths, angles, areas and volumes for a document unit. The
  text a field opens with is the shortest that reads back as the identical
  `f32`, so opening and closing a field changes nothing. `Step` picks round
  drag steps and lands on them. Kernel messages carry lengths as
  `{len:<metres>}`, which `show_lengths` writes out.
- `expression` is the one parser: arithmetic in `f64` with units, functions and
  names, checked for dimensions. A bare number in a length means the document
  unit. `1/8in` is an eighth of an inch wherever it stands, and `1/(8in)` is one
  over eight inches. A stored `Expression` keeps the unit it was typed in, so
  changing the document unit never changes a model. `evaluate_all` orders a set
  by what it uses and names the members of a loop.
- `params` holds the named parameters of a document. A formula that stops
  working keeps its last good value and reports why. An edit, a new parameter or
  a rename that would stop a working formula is refused.
- `Scene::evaluate_parameters` applies them: parameters first, then the formulas
  of sketch dimensions and features. It returns what failed and why, the parts
  whose stamp moved and the sketches whose dimensions changed. A value the
  feature refuses, such as a negative radius, is reported and the old one stays.
  It updates dimensions but does not move curves, and it does not reach sketches
  embedded in features. The editor does not call it yet.

## Current performance boundaries

Wireframe, Solid and Material Preview render at the window's backing pixel density,
including 2× Retina displays. Oversized viewports scale uniformly into a
2560 × 1600 budget before even-dimension NV12 alignment, keeping their aspect
ratio within rounding precision. Moving between displays updates the backing scale.
Rendered retains one render pixel per logical point for its path-tracing budget.
The public renderer permits up to 8192 × 8192; the UI currently exports at the
active mode's viewport resolution. Core document limits protect
resource use but are not tested interactive-performance guarantees.

Wireframe and Rendered use software BVH traversal; Solid and Material Preview can
share native Metal ray-tracing acceleration structures. Opaque preview scenes
use a specialized pipeline without glass continuation state. wgpu modes pick a
ray traversal per device (`accel.rs`): hardware ray queries where the adapter has
them, over one acceleration structure per mesh and one over the objects
(`hardware_scene.rs`), otherwise an eight-wide
compressed BVH (`wide_bvh.rs`) collapsed from the binned-SAH binary BVH, which
`SUPERSOLID_TRAVERSAL=binary` keeps as the reference. Every traversal returns
the reference closest hit, so films match within noise. The wide BVH matches
bit for bit in the regression test; on the shots, a few paths past the fourth
bounce diverge where the shader compiler rounds the inlined triangle test
differently. Ray queries match up to intersection rounding. Browsers use the
wide BVH. While Sculpt mode shares a live mesh with the renderer, every
device traces the binary BVH, whose nodes the patch pass refits in place
under each stroke (`live.rs`, `patch.wgsl`); wgpu 31 can only rebuild a
hardware acceleration structure, which costs far more than a frame at a
million triangles. The binary kernels compile on the first attach, and
leaving Sculpt returns to the device's own traversal.

On Metal the renderer expands every WGSL function call before wgpu sees the
kernels (`inline.rs`). Apple's compiler generates wrong code for a kernel this
large once it keeps some functions as calls: lobes, outlines and traversals
came out wrong, and some builds hung the GPU, which can take the desktop down.
Which functions stay calls changes with unrelated edits. Create shader modules
with `portable_source`, never from the text directly. A shader that cannot be
expanded is an error on Metal. Vulkan, DirectX and browsers compile the WGSL as
written; `SUPERSOLID_INLINE_SHADERS=1` expands it natively everywhere, to test
the expansion on another driver.

Geometry validation, triangulation, BVH construction,
OBJ/STL I/O and history cloning remain CPU work. Project/OBJ/STL parsing and disk writes
run on background executors. Scenes share their meshes, so snapshots and undo steps
copy no vertices, and picking walks one tree per mesh that moves with its objects.
Subdivision and edits of a large mesh's own vertices still run on the UI thread and
can pause. [PERFORMANCE.md](PERFORMANCE.md) has the budgets, the path from input to
screen and the latency bench. B-rep
regeneration never runs on the UI thread: it happens in the CAD worker, where
parts with many booleans take a few tenths of a second from scratch and edits to
the last feature reuse the memoized bodies before it; drags stay at frame rate
because they draw the last exact solid bent into shape until the kernel answers.
The edit count and the project epoch reject stale loads and preserve edits made during
an asynchronous save. Material Preview produces deterministic IBL shading in one
frame; its reflections use the environment and contact shading approximates
occlusion. Rendered has optional Open Image Denoise reconstruction for the viewport
and exports; its original Monte Carlo film continues accumulating independently.
Adaptive sampling is not implemented. See [AI denoising](DENOISING.md) for the
three-pass HDR pipeline, asynchronous scheduling and runtime distribution.

The [validation record](VALIDATION.md) documents the tests and local measurements
actually executed. Future performance work can replace GPU traversal or history
storage behind these crate boundaries without changing scene serialization.
