# Performance: every input on the next refresh

An input should show its result on the very next display refresh, and never more
than one frame later. At 120 Hz a refresh is 8.3 ms. This document says how an
input reaches the screen, what each step may cost, which rules keep it that way,
how a CAD tool shows its solid during a drag, and how to measure all of it.

## From input to screen

An input that lands between refresh `k - 1` and refresh `k` is drawn by the
display link's tick at `k` and is on the glass at `k + 1`. That is on time, and
nothing on this path may add a tick.

| Step | Where | Waits |
| --- | --- | --- |
| Event handler changes the document, camera or tool | `viewport.rs`, `cad_tools/`, `props.rs` | none |
| `Studio::invalidate` starts a new generation | `app.rs` | none; several changes in one event share one render |
| `submit_render` makes a `Snapshot` and hands it over | `app.rs`, `part_preview.rs` | end of the same event, no timer |
| The render thread takes the newest request; older ones are dropped | `render_worker.rs` | the frame already in flight |
| `Snapshot::drawn` bends pending solids; the renderer uploads what changed and draws | `part_preview.rs`, `hardware_scene.rs`, `portable.rs` | GPU |
| The display link ticks; GPUI draws the window | `app.rs`, `viewport.rs` | up to 4.5 ms for a frame that is nearly done |
| The compositor shows the renderer's own surface | `surface.rs`, `vendor/gpui_platform_apple` | next refresh |

Two waits are deliberate. `catch_up_frame` lets a draw wait at most `FRAME_WAIT`
(4.5 ms) for the 3D frame, and only when the worker expects to make it, so the
solid and its overlays move together. `STARTUP_HOLD` keeps the first image back
until the startup part is evaluated, or 1.5 s have passed. Typed values and
toggles in a tool ask the kernel after a 220 ms pause; drags do not go through
that timer.

## Budgets

| Work | Budget | Thread |
| --- | --- | --- |
| Event handler | 0.5 ms | UI |
| Snapshot and hand-over | 0.5 ms | UI |
| Drawing the window, without the wait for its 3D frame | 2.5 ms | UI |
| Preparing and uploading what an edit changed | 1.5 ms | render |
| Drawing the 3D view at full size | 3 ms Solid, 4.5 ms Material Preview | GPU |

The last line is what a rasterised Solid and Material Preview have to reach at
about 2400 × 1600. Until then `frame_pacing.rs` draws a view that is moving at a
half, third or quarter of its size, whatever brings a frame under
`GPU_BUDGET_MS`, and at full size again 70 ms after the last change (250 ms while
a button still holds the drag). A renderer that fits the budget is never scaled,
nothing at rest is, and exports never are. The first frame after a rest is at full
size unless a drag is known to be under way, so a click that selects something
costs one full frame.

### What misses the budget

Hover, tool switches, the sketch cursor and the tools' ghosts were on time for every
measured input. The rest is not there yet. This is how many refreshes late it is in
Material Preview, over two runs of the bench at 2362 × 1600 pixels on an M4 Pro that
was busy compiling (load 13 to 19; a development build with the app crate at
`opt-level = 2`):

| Input | Median | 95th percentile | Because |
| --- | --- | --- | --- |
| Orbit, pan, zoom, moving an object, dragging an extrude | 1–2 | 1–5 | 6–11 ms of ray tracing, even at a quarter of the size |
| Dragging a feature's value or Push/Pull | 2–4 | 3–7 | the same, and 5–11 ms to bend the mesh, upload it and build its structure |
| Moving a mesh of 560,000 triangles | 4–5 | 6–10 | the same, and 16–18 ms to write its 108 MB of world-space triangles again |
| A click that selects something after a rest | 11–16 | | one frame at full size, on screen 105–147 ms after the click |

Orbits in Solid and Rendered are 0–1 late at the median. Clicks in quick succession
count as movement, so the bench's `select` gives 1 at the median; the last row is its
`first_latency_ms` in the two smaller scenes.

A rasterised view with buffers in the mesh's own space removes the ray tracing, the
structures and the rewrite, and has no need for a smaller picture.

## Rules

- **Nothing slow on the UI thread.** No kernel call, tree build, mesh copy, hash of
  vertices or blocking readback in an event handler or a draw. A step that is
  linear in the triangles belongs on the render, kernel host or a background
  thread.
- **Change the scene, then call `invalidate(true)`.** Call `invalidate(false)` for
  the camera and display settings, and `refresh_view` when the document stays the
  same but the picture should not (a kernel result it waited for, a tool's
  candidate). Every `Snapshot` has a revision of its own, and the renderer repeats
  its last picture for a revision it has seen.
- **Meshes are shared.** `MeshData::mesh` is a `SharedMesh`: cloning a scene copies
  no vertices, and the first write makes a copy. Taking `&mut` to a mesh that is
  not going to change drops its cached tree, so test first.
- **Name geometry by `SharedMesh::id()`.** Equal ids mean equal content. Anything
  made from a mesh (vertex buffers, acceleration structures, outlines) is cached
  under the id and never compared by its vertices.
- **A move uploads no geometry.** Object transforms change on every frame of a drag,
  meshes do not.
- **Latest value wins.** Do not queue work per input. The render mailbox holds one
  request; the kernel holds one job running and one waiting per part.

### For a rasterised view

Keep one vertex and index buffer per `SharedMesh::id()` in the mesh's own space,
and the transforms, materials and selection in small per-object buffers. Draw the
scene that `Snapshot::drawn` returns: it already contains the bent solids, each
with a new id. `MeshGeometry::after` prepares a changed mesh from its last version
and keeps its connectivity (`bvh.rs`). A bent mesh has the triangles of its exact
mesh minus those that became flat, plus walls where there were none, so do not
expect index counts to stay equal. Report the GPU time in `Frame::gpu_ms`: pacing
reads it and stops scaling the view by itself. Return `Frame::reused` as `true` when
the last picture is handed back.

The hardware ray tracer does this for its structures only. It keeps one structure
per mesh id and one over the objects, but its shading data is in world space, so
moving an object writes that object's triangles again. The software traversals
(no ray tracing hardware, and browsers) still rebuild their tree after a move.

## CAD drags

A kernel evaluation takes from a few milliseconds to seconds, so a drag never waits
for one. The solid on screen is the last exact mesh bent into the wanted shape; the
exact result replaces it when it arrives, and results for values the drag has left
are dropped. The document only ever holds exact results: undo, save, export and
measurements never see a bent mesh.

`supersolid_cad::preview` describes the bend:

```rust
// UI thread. Compares two feature lists and looks at no geometry.
let mut preview = PartPreview::new(exact_mesh, part_it_was_made_from);
let recipe: Option<Recipe> = preview.between(&wanted_part);

// Render thread. Linear in the mesh; made once, shared by clones.
let mesh: Option<SharedMesh> = recipe.unwrap().mesh();
```

`between` returns `None` when no bend leads from one version to the other: another
feature kind, more than one changed feature, a sketch edit, or a face that is not in
the mesh. The last exact mesh is then drawn unchanged until the kernel answers. A
bend slides flat faces along their normal (`Motion::Slide`) or changes the radius of
round walls (`Motion::Grow`).

`part_preview.rs` in the app keeps the exact meshes (`PartPreviews`) and says what to
draw (`Snapshot`, `MeshEdit`). What a change to the app has to do:

- **An inspector or on-canvas drag of a feature's value**: edit the part in the
  document on every move and call `invalidate(true)`, as `feature_drag_move` does.
  The preview, the hold on the kernel and the exact result follow by themselves.
  Make sure `Studio::view_held` is true while the button is down.
- **A tool whose result is not in the document yet** (Push/Pull, Extrude): build the
  candidate part from the tool's state and add it in `Studio::snapshot`, next to
  `draw_push_pull`. Extend `follow_tool` with a key that changes whenever the
  candidate does; it runs after everything that notifies the window. If the last
  mesh cannot be bent into the candidate, ask the kernel once under
  `preview_job(part)` and bend later values from that answer. On commit call
  `previews.adopt`, so the document starts from the mesh already on screen.
- **A new feature kind or parameter**: answer in `preview::motions` with the faces it
  moves, in part space, and add a test that compares the bent mesh with
  `regenerate`. Nothing in the app changes.
- **A new kernel or tessellator**: keep `PartData::stamp` a hash of the content, put
  one group per face a person sees in `Mesh::groups` (bends move whole groups), and answer
  every version that is evaluated, even a stale one: `PartPreviews::received` starts
  the next bends from it.

While a described drag moves, `sync_parts` holds the kernel back, because an
evaluation cannot be stopped once it began and would delay the final one. The kernel
is asked when the drag rests for 250 ms, or ends.

What a bend does not show: a cut that breaks through or a face that passes another
one is clamped at the far side until the exact result arrives, and next to anything
that is not a straight wall (a fillet, say) the shape is only close. Picking,
snapping and edge highlights use the document's mesh, which stays exact and so stays
behind during the drag. Revolve and chamfer drags have no bend and wait for the
kernel.

## Measuring

The app measures itself. The bench opens a hidden window that takes no focus, sends
real pointer and key events through the real handlers, render worker and window
drawing against a virtual 120 Hz clock, and writes JSON:

```sh
cargo build --locked -p supersolid
SUPERSOLID_BENCH_PROFILE="dev" target/debug/supersolid \
  --latency-bench artifacts/latency.json               # everything
target/debug/supersolid \
  --latency-bench artifacts/latency.json 200-objects/move-object orbit
```

`cargo build` leaves the app crate itself unoptimised, which adds to every handler
and draw. Pass `--config 'profile.dev.package.supersolid.opt-level=2'` before you
compare with the figures above, and name the profile in `SUPERSOLID_BENCH_PROFILE`:
the program cannot see it.

Filters match parts of `scene/interaction`. The scenes are `cad-part`,
`200-objects` and `mesh-500k` (more than 500,000 triangles). The interactions are
orbit, pan and zoom, orbits in Solid and Rendered, hover, select, gizmo move, number
field, tool switch, sketch cursor, the push/pull and extrude ghosts, and the
push/pull, extrude and feature drags.

`frames_late` is 0 when the draw that starts at the first refresh after the input
shows the result and ends before the next one. For a drag of a solid only a frame
that shows the solid with that value counts, and only one the renderer drew anew:
`frames_repeated` counts the others, and should be 0. `unchanged` inputs asked for
the value already on screen. `render_width_px` shows whether pacing reduced the view.
`draw_cpu_ms` excludes the wait for the 3D frame, which is `draw_waited_ms`.

Frames are drawn but not handed to the compositor, which adds one refresh for
everything. Compare medians, repeat runs, and read the load averages in the file:
the numbers rise quickly on a busy machine.
