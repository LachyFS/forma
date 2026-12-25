# Supersolid UX audit

Date: 2026-12-12. Scope: Supersolid as it stands today, compared with Blender 5.0.1. The aim is
for Supersolid to match Blender wherever artists depend on it and to beat it on clarity. This
document has four parts:

- **A. Feature gaps.** What is missing, with priorities.
- **B. Critique.** Concrete changes to the UI that exists today.
- **C. Specs.** Wireframe-level specs for the surfaces still to come.
- **D. Rules.** The design rules that keep Supersolid better than Blender as it grows.

[SHOTS-UI.md](SHOTS-UI.md) defines the fixed screenshots that measure progress every round.

## Inputs

**Blender reference captures.** These are Blender 5.0.1 in GUI mode, driven by
`cook/refs/blender_capture.py`. Each state runs in its own Blender process. The window was
asked for at 1512 x 960, but the display clamped it to 1512 x 856 logical. The PNGs are
3024 x 1712.

| File | State |
| --- | --- |
| `cook/refs/ui/B01-default.png` | Layout workspace, default cube |
| `cook/refs/ui/B02-edit-modifiers.png` | Edit mode, Subdivision + Mirror + Bevel stack in Properties |
| `cook/refs/ui/B03-shading-nodes.png` | Shading workspace, Principled BSDF with Noise and Color Ramp |
| `cook/refs/ui/B04-cycles-viewport.png` | Cycles rendered camera view of five material spheres |
| `cook/refs/ui/B05-animation-dopesheet.png` | Animation workspace, keyed cube, dope sheet |
| `cook/refs/ui/B06-uv-editing.png` | UV Editing workspace, unwrapped cube |
| `cook/refs/ui/B07-sculpt.png` | Sculpting workspace, level 6 ico sphere |
| `cook/refs/ui/B08-scripting.png` | Scripting workspace, Python in the Text Editor, console, Info log |

**Supersolid captures.** These are 107 scenarios from `./target/debug/supersolid --ui-capture
cook/refs/ui/current`, saved in `cook/refs/ui/current/`. Windows came out at 1512 x 884 logical
(3024 x 1768 PNG). The ones read most closely for this audit:

- `workspace.png`, `edit-mode.png`, `render-tab.png`, `rendered-mode.png`
- `material-preview.png`, `empty-scene.png`, `no-selection.png`, `inspector-scrolled.png`
- `commands-mesh.png`, `add-menu.png`, `transform.png`, `tools-adjust.png`
- `tools-extrude-join.png`, `tools-chamfer.png`, `timeline.png`, `timeline-menu.png`
- `draw-profiles.png`, `measurements.png`, `narrow.png`
- `help.png`, `shader-editor.png`, `preview-lighting.png`, `view-menu.png`, `theme-picker.png`
- `stl-export.png`, `updates.png`

**Code read.**
- `crates/supersolid-app/src/ui/`: tokens, inspector, hud, slots, outliner, timeline, overlays
- `crates/supersolid-app/src/capture.rs`
- `crates/supersolid-core/src/scene.rs`, `material.rs`
- `README.md`, `docs/MATERIALS.md`

**Capture caveat.** Nine overlay states came out with an empty scrim or no card at all:

- `help.png` and `help-paper.png`
- `shader-editor.png`
- `preview-lighting.png`
- `view-menu.png` and `timeline-menu.png`
- `theme-picker.png`
- `stl-export.png`
- `updates.png`

These overlays animate in, so the capture fires before they are visible. Their critique below
comes from code, not pixels. See B9.

## Top 15 changes, ranked by impact

| Rank | Change | Why it matters | Measured in |
| --- | --- | --- | --- |
| 1 | Add the layout skeleton. A bottom dock (Timeline, Nodes, Code, Agent) spans the viewport width. Inspector tabs become Object, Material and Render, sitting above the object header. Sculpt becomes a fourth mode. | Every future feature needs a home. Without one, each new feature becomes another modal or another floating bar. | U1 to U8 |
| 2 | Add a non-destructive modifier stack that uses the same row anatomy as part history. In Object mode, ⌘B adds a Bevel modifier. | It is the core of Blender-class mesh work. Subdivision is destructive today. | U2 |
| 3 | Add edit tools (loop cut, knife, per-edge bevel, merge, dissolve, bridge, proportional editing) with one shared HUD grammar. | These are the biggest modelling gap. One grammar makes them learnable. | U2 |
| 4 | Add an OpenPBR Material tab. Lobes show their weight, open when the weight is above 0, and have a texture socket on every value. | It replaces the PBR / Glass / Custom split. It is clearer than Principled BSDF's long wall of inputs. | U3 |
| 5 | Make the Render tab scene-scoped and independent of the viewport mode. Add presets, adaptive sampling, clamp, view transform and output settings. | Today render settings vanish unless the viewport is in Rendered mode. | U4 |
| 6 | Make lights real objects, with outliner rows, an inspector, gizmos and Add menu entries. | The startup key light is an emissive mesh, and Add has no Light at all. | U4 |
| 7 | Replace the shader editor modal with a Code dock tab: WGSL only, compile 300 ms after typing stops, inline diagnostics, presets, `@ui` sliders. | The modal hides the scene it is editing. Errors give no location. | U8 |
| 8 | Add an animation timeline and dope sheet. Autokey state is visible, I keys the hovered value, fields carry key diamonds, and there is a lite curve view. | It is a program goal. Blender's autokey state is easy to miss. | U5 |
| 9 | Add a UV editor as a split inside Edit mode, with sync selection, live unwrap and texel density. | It removes Blender's separate UV workspace and selection-sync confusion. | U6 |
| 10 | Add an Agent log with per-call undo, change pulses and "Copy as CLI". | Agents need to show what they changed, and you need to be able to revert it. Blender's Info log is passive text. | U8 |
| 11 | Fix capture and state bugs: overlays captured invisible, the viewport lagging theme changes, stale status messages. | We cannot judge dialogs today, and stale UI reads as broken. | All |
| 12 | Demote the accent-filled Export button and keep accent for selection and active state. Make active look different from selected. | There are too many accent elements, so nothing stands out. | U1 |
| 13 | Give fields clear affordances: a fill on bounded sliders, a hover cue for scrubbing, a real color picker, units inside fields. | Fields look like static text. Color can only be typed as numbers. | U1, U3 |
| 14 | Add outliner hover toggles, filters and search. Add Light, Camera and Empty to the Add menu. | These are basic scene management features. | U1, U4 |
| 15 | Rename the CAD "timeline" to "History" and show it once, not twice. | It frees "Timeline" for animation and removes the duplicate list. | U1 |

## A. Feature gaps

Priorities:

- **P0** is needed before Supersolid can claim to be a Blender-class suite. Build it in the
  next rounds.
- **P1** is expected parity that working artists will miss within a week.
- **P2** is depth, or a niche.

"Today" describes the code and README as of this audit.

| Blender area | Blender capability | Supersolid today | Priority | Where Supersolid can be better |
| --- | --- | --- | --- | --- |
| Modelling | Primitives: cube, UV and ico sphere, cylinder, cone, torus, plane, circle, grid, monkey | Cube, sphere, cylinder, torus, plane, plus CAD part primitives | P1 | Drag on a surface to place and size a primitive, as Draw mode does. Show a live HUD for segments and radius. Type dimensions in metres while placing. |
| Modelling | Component select: vertex, edge, face, loop and ring (Alt click), shortest path, similar, grow and shrink | Vertex, edge and face modes. Select all, linked (L), invert, box (B) | P0 | Preview the loop on hover before the click. Double-click selects a loop, so no modifier key is needed. Grow and shrink with ⌘+ and ⌘−. |
| Modelling | Extrude, inset | Both, with Extrude HUD and adjust panel | Done | Already better. The adjust panel and typed expressions beat Blender's F9 panel. |
| Modelling | Loop cut and slide | Missing | P0 | Wheel to set the cut count before clicking. A pill shows "2 cuts". The preview warns where a loop stops at a triangle (C2). |
| Modelling | Knife | Missing | P0 | Reuse Draw mode's snap glyphs and typed lengths and angles. "Cut with sketch" projects a Draw sketch onto the mesh. |
| Modelling | Per-edge bevel with segments, profile, clamp | Whole-object bevel on meshes (⌘B). Straight-edge chamfer on parts | P0 | Draw width labels in the viewport. Show a profile thumbnail in the adjust panel. A clamp hit says so ("Clamped at 0.12 m"). |
| Modelling | Merge, dissolve, delete menu (X with 10+ items) | Delete object only. No component merge or dissolve | P0 | Delete removes whatever is selected in the current component mode. ⇧Delete dissolves it. Merge (M) reports "Removed 12 vertices". |
| Modelling | Bridge edge loops, fill, grid fill | Missing | P1 | Bridge is a HUD tool with twist and cuts. Mismatched loops get an explanation, not a silent failure. |
| Modelling | Proportional editing (O) with falloff types | Missing | P1 | Show the radius in metres as a viewport label. Falloff picker with curve thumbnails. |
| Modelling | Snapping: increment, vertex, edge, face, volume | Draw mode snapping and inference. Push/pull snaps to parallel face heights | P1 | Bring Draw mode's inference to 3D transforms, with the same glyphs everywhere. |
| Modelling | X-mirror editing, symmetry | Missing | P1 | Mirror modifier gizmo, plus a symmetry chip in the Edit sub-toolbar. |
| Modelling | Exact CAD solids, sketches, feature history, STEP | Not available without add-ons | Done | A unique strength. B-rep parts sit next to meshes, with booleans across both types. |
| Modelling | Curves, text objects, Grease Pencil | Sketches only | P2 | Draw mode sketches can become curve objects later. |
| Modifiers | Non-destructive stack, about 50 modifiers, apply, reorder, per-mode visibility | Missing. Subdivision is destructive | P0 | Same anatomy as part history, with a rollback marker. Names never truncate. Gizmos on hover. ⌘B in Object mode adds Bevel. |
| Modifiers | Generate set: Subdivision, Mirror, Array, Bevel, Solidify, Boolean, Weld, Remesh, Decimate | Booleans exist as destructive features that keep their history | P0 / P1 | P0: Subdivision, Mirror, Array, Bevel, Solidify, Boolean. P1: Weld, Remesh, Decimate, Weighted normal, Displace, Simple deform. |
| Modifiers | Geometry Nodes | Missing | P2 | Reuse the material node editor's canvas and socket language. |
| UV | Unwrap (angle based, conformal), smart project, projections, seams | Missing. Textures use generated Box, Sphere or Plane mapping | P0 | Live unwrap on by default. Seams update islands as you mark them. U opens a popover with method thumbnails. |
| UV | UV editor: islands, pin, pack, align, straighten, stretch display, sync selection | Missing | P0 | A split inside Edit mode, not a workspace. Sync selection on by default. A stretch heatmap and a coverage readout. |
| UV | Texel density (add-ons), UDIM | Missing | P1 / P2 | Show texel density in px/m natively, with "Match density" across objects. UDIM is P2. |
| Sculpt | 30+ brushes, falloff, strokes, symmetry, masks, face sets | Missing | P1 | About 10 brushes on the tool rail and the rest in a popover. No permanent asset shelf. The radius ring shows px or m. |
| Sculpt | Dyntopo, voxel remesh, multires | Missing | P1 / P2 | Remesh and Multires live in the modifier stack. A banner offers to remesh when the mesh is too coarse. |
| Materials / nodes | Principled BSDF, Cycles shader nodes | PBR (color, roughness, metallic, IOR, emission), Glass and Custom code. Five presets | P0 | An OpenPBR Material tab with progressive disclosure: one surface model instead of the PBR / Glass / Custom split. |
| Materials / nodes | Shader node editor: search to add, previews, groups, frames | Missing | P0 | A docked editor holding the same data as the panel. Previews on nodes. Search runs from a dropped link. No separate workspace. |
| Materials / nodes | Image and procedural textures, mapping, UV maps | Five texture slots (PNG, JPEG) with generated mapping | P1 | A socket dot on every value connects a texture in two clicks. Add procedurals (Noise, Voronoi, Checker, Gradient, Wave). |
| Materials / nodes | Asset browser, material library | Five surface presets | P1 | A preset grid with real OpenPBR presets (glass, car paint, velvet, rubber), saved locally. |
| Shader code | OSL script node (CPU only) | Custom surface modal: Metal or WGSL depending on backend, ⌘Return to apply | P0 | WGSL everywhere, native and web. Compiles live with inline diagnostics, keeps the last good shader, offers presets, turns `@ui` uniforms into sliders. Beats OSL. |
| Lighting | Point, sun, spot, area lights, IES, light linking, portals | `LightKind` exists in core, but the startup "Key · area light" is an emissive mesh. No light in Add | P0 | Real lights: colour in Kelvin, power in W, an aim handle that snaps to surfaces, solo per light, and a three-point rig preset. |
| Lighting | World: HDRI, sky texture, strength, rotation | World color and strength. HDRI is a preview-only session setting | P0 | One World row in the outliner. Preview HDRI and render world can be linked with one toggle. |
| Lighting | Light linking, shadow linking, IES | Missing | P2 | Later. |
| Render | Samples, adaptive noise threshold, time limit | Sample target, shown only in Rendered mode | P0 | Quality presets (Draft, Preview, Final) with an ETA. Settings never hide based on the viewport mode. |
| Render | Light paths: bounces per type, clamping, caustics | Bounce limit | P0 | Total bounces up front. Per-type values and caustics under More. |
| Render | Denoising (OIDN, OptiX), viewport and final | OIDN for viewport and PNG, quality setting | Done | Keep. Expose the viewport start sample and prefilter under More. |
| Render | Color management: AgX, Filmic, Standard, exposure, looks | Exposure and an ACES-style curve | P0 | AgX default, plus ACES 2.0, Khronos PBR Neutral and Standard. Every option has a short note. |
| Render | Volumes, SSS, DOF, motion blur, render passes and AOVs | None implemented | P1 / P2 | P1: SSS and volumes (needed for OpenPBR subsurface), camera DOF. P2: passes, motion blur. |
| Render | Output: resolution, scale, format (PNG, EXR), animation, CLI render | PNG at viewport size | P0 | Output in the Render tab. "Render animation" writes a frame sequence. The CLI renders headless. |
| Animation | Keyframes, autokey, keying sets | Missing | P0 | I over any field keys it. Recording shows on the viewport border. "Changed, not keyed" warns before a value is lost. |
| Animation | Timeline, dope sheet, graph editor, NLA | Missing | P0 / P1 / P2 | P0: timeline and dope sheet in the dock. P1: lite curve view with easing presets. P2: NLA. |
| Animation | Constraints, drivers, armatures, shape keys | Missing | P2 | Track-to and child-of constraints first, as P1, for cameras and lights. |
| Scene management | Outliner: collections, parenting, visibility toggles, filters, search | Collections, parenting, rename, hidden rows show an eye. No filters or search | P1 | Hover toggles, a filter popover, and a type count per collection. |
| Scene management | Cameras as objects, multiple cameras, DOF | Camera is part of the document view | P1 | Camera objects with lens in mm and a "Look through" toggle. "Render from" picks the camera or the current view. |
| Scene management | Instancing, linked duplicates, libraries | Linked instances are preserved through edits | P1 | Show instance count in the outliner. ⌥D duplicates as linked. |
| Scene management | Multiple scenes, view layers | One scene | P2 | Later. |
| Import / export | glTF, FBX, USD, OBJ, STL, PLY, Alembic, SVG | OBJ, STL import and export. STEP import and export for parts. PNG render | P0 / P1 / P2 | P0: glTF/GLB, which the web build needs. P1: USD, EXR output. P2: FBX, PLY, Alembic. Every format is listed, dimmed with a reason when it does not apply (already done for Export). |
| Scripting / automation | Python API, Text Editor, console, Info log, add-ons | No scripting. Capture and render-smoke harnesses only | P0 | Commands are the API. The palette, CLI, agent skills and WebMCP all call one registry. The Agent log replaces the Info log. |
| Scripting / automation | Command-line rendering and batch work | `render-smoke` test binary only | P0 | A `supersolid` CLI (render, export, run a command list). Every UI action offers "Copy as CLI". |
| Preferences / input | Keymap editor, industry-compatible keymap | Fixed shortcuts, a help overlay (H or ?) and a palette | P2 | A Blender keymap preset (P1) eases switching. A full editor is P2. |
| Collaboration / web | No browser build. No live collaboration | Native only. The wgpu backend is the path to WebGPU | P0 | The same UI runs in the browser. WebMCP exposes the command registry to page agents, with permission scopes. |
| Collaboration / web | Shared files | `.supersolid` files | P1 / P2 | P1: share a read-only link to a scene from the browser build. P2: multi-user editing. |

## B. Critique of the current captures

Each item names the element and the capture it comes from, then states the change. Items are
grouped by theme. Inside each theme they run in order of impact.

### B1. Layout and information architecture

1. **Inspector tabs sit under the object header** (`workspace.png`, `render-tab.png`). The
   Object and Render tabs appear below "Bracket · Part", so the Render page reads as the
   Bracket's render settings.
   - **Change:** move the tab strip above the header.
   - The Object and Material tabs start with the object header.
   - The Render tab starts with a scene header: a scene icon and "Studio study".
2. **The Render page changes with the viewport mode** (`render-tab.png` against
   `rendered-mode.png`). In Solid mode the Render tab shows Preview lighting and Viewport
   display. Path tracing and AI denoising appear only in Rendered mode, and the call to action
   flips between "Export image…" and "Render image…".
   - **Change:** the Render tab always shows render settings and always says "Render image".
   - Preview lighting moves to the lighting popover (the sun button), which already exists.
3. **Part history appears twice** (`workspace.png`). The inspector History list (rows 1 to 5:
   Profile, Gusset, Base holes, Upright holes, Chamfer) repeats in the floating chip bar at the
   bottom of the viewport.
   - **Change:** make the inspector History list the only one by default.
   - Remove the index numbers.
   - Keep the chip bar as an optional "History bar" in the view menu, off by default.
   - Rename "timeline" to "History" in the UI and the README, so "Timeline" means animation.
4. **The bottom-center slot is contested** (`transform.png`, `tools-extrude-join.png`). The
   Move or Extrude HUD stacks above the history chips. That is two floating bars, about 90 px
   tall, over the most useful part of the viewport.
   - **Change:** the bottom-center slot holds one bar at a time.
   - A running tool's HUD replaces the History bar.
   - Everything persistent moves into the dock.
5. **One long inspector column** (`inspector-scrolled.png`, `edit-mode.png`). In Edit mode the
   Surface presets sit at the very bottom. Once scrolled, Transform is cut off. There is no
   place for material depth.
   - **Change:** add a Material tab.
   - Make section headers sticky while their section scrolls.
   - Remember collapsed state per section and per object type.
6. **No region for bottom editors.** Timeline, nodes and code have nowhere to go, which is why
   the shader editor is a modal today.
   - **Change:** add the bottom dock (C0).

### B2. Spacing and density

1. **The view controls cluster** (`workspace.png`, top right) has 13 icon buttons in three
   groups and takes about 475 logical px.
   - **Change:** leave in the bar: the view menu with projection, the four shading modes, and
     the lighting button.
   - Move frame selected, frame all, grid and measurements into the view menu.
   - They keep their keys: F, Home, ⇧M.
2. **The Edit mesh action grid** (`edit-mode.png`) has six 32 px buttons, a Select row and a
   title card ("Edit mesh / Face mode · Tab returns to Object mode"). Together they take about
   200 px.
   - **Change:** drop the title card. The mode is already shown in the title bar, the
     sub-toolbar and the status bar.
   - Use 28 px buttons, with a keycap on every keyed action.
   - Put Triangulate, Flip normals and Normals out under More.
   - Add Loop cut, Knife, Bevel and Merge to the visible six.
3. **Transform carries actions** (`workspace.png`). The Apply (Scale, Rot & scale) and Origin
   (To geometry center) rows look like property rows but are one-off actions.
   - **Change:** move them to a ⋯ menu in the Transform header.
   - Transform becomes four rows: Location, Rotation, Scale, Dimensions.
4. **Outliner and inspector spacing** fits a 28 px row rhythm and is good. Keep ROW_H 28 and
   LABEL_W 84 as the single row anatomy for every new panel.

### B3. Typography

1. **Units live in labels in Transform** ("Location m", "Rotation °") but inside values
   everywhere else (viewport labels "0.1 m", history "0.14 m", HUD "0.95 m"). "Rotation °"
   reads like a stray glyph.
   - **Change:** show units as a faint suffix inside the field ("0.35 m", "24°"), the same as
     the viewport and the HUD.
2. **Section header hierarchy** ("Part", "Transform", "Surface" at 13 px semibold) works. The
   "History" sub-label (12 px muted) competes with the "5 features ▾" summary in the Part
   header.
   - **Change:** one level per section.
   - The header carries the summary.
   - Sub-groups use 12 px medium text_muted with no extra spacing above.
3. **Keep** Inter with tabular figures and the type ramp (10, 11, 12, 13, 15). Use no
   uppercase labels anywhere. Monospace is for code only.

### B4. Hierarchy and color

1. **The accent-filled Export button** is the loudest element in every capture, including the
   empty scene (`empty-scene.png`). Export is not the main task while modelling.
   - **Change:** make Export a neutral control button with an icon.
   - Only the commit action inside a flow gets an accent fill: Done in a HUD, Render image in
     the Render tab, Unwrap in the UV empty state.
2. **Accent means too many things.** Mint marks:
   - the active mode
   - the active tool
   - outliner selection
   - toggles that are on (grid, current shading mode)
   - the Export fill
   - the viewport selection outline
   - the history rollback marker
   - the status dot

   **Change:** accent means selected or active, plus the one commit button. Toggles that are
   on use the raised surface with full text color. Status dots use the success color.
3. **Active and selected look the same.** In the viewport and the outliner, the active object
   and other selected objects share one outline.
   - **Change:** the active object gets a 2 px accent_text (#84dcc3) outline. Other selected
     objects get a 1.5 px accent_border (#3b6d5f) outline.
   - In the outliner, the active row gets a 2 px left bar plus accent_soft. Other selected
     rows get accent_soft only.
4. **The "Light" surface preset** (`edit-mode.png`, Surface row) is a cream swatch: beige, and
   an emissive preset with no cue that it emits light.
   - **Change:** remove it. Emission becomes a lobe in the Material tab (C3), and the startup
     key becomes a real light (C7).
   - Presets become Jade, Porcelain, Copper, Graphite, Glass, Rubber, Car paint and Velvet.
5. **The viewport lags theme changes** (`add-menu.png`, `transform.png`, `view-menu.png` stay
   light grey after the Paper scenarios; `help-paper.png` has Paper chrome over a dark
   viewport).
   - **Change:** the viewport clear color and grid must follow the theme in the same frame.
     This is a bug (B9).

### B5. Affordances

1. **Scrub fields have no hover cue** (`workspace.png`, Transform). They look like static text
   boxes.
   - **Change:** on hover, show a 1 px border_strong edge, an ew-resize cursor, and faint 6 px
     chevrons at both ends.
   - Dragging scrubs, ⇧ for fine and ⌘ for snapped steps. A click edits the text. This
     already works and should be discoverable.
2. **Bounded values look unbounded.** Roughness and Metallic (0 to 1) look the same as IOR
   and Emission.
   - **Change:** bounded fields show a neutral fill bar (border token #303237) behind the
     value.
   - The fill is never accent, which stays reserved for selection.
3. **Color fields are R, G, B numbers with a 12 px swatch** and no picker.
   - **Change:** a swatch-first color field (28 px swatch, then hex).
   - A click opens the picker (C3). Kelvin is available for lights and emission.
4. **The tool rail is icon only** (`workspace.png`, left). Push/Pull and Chamfer use glyphs
   nobody can guess, and keys are not shown.
   - **Change:** after 300 ms, a tooltip shows the name and keycap.
   - The rail shows its active tool's name in the status bar.
   - Draw mode's labelled tool bar (`draw-profiles.png`) is the model to follow.
5. **The four shading circles have no labels.** They are distinguished only by fill pattern.
   - **Change:** a segmented control whose active segment shows its label ("Solid") and
     whose other segments are icons.
   - Tooltips give the keys: X, C, V, and the Z pie.
6. **The Operation segmented control is inconsistent.** In the feature inspector only the
   selected option has a label (Cut), while the Extrude HUD labels New, Join, Cut and
   Intersect (`tools-extrude-join.png`).
   - **Change:** label every segment when there are four or fewer, in both places.
7. **Outliner visibility is hidden.** Only rows that are already hidden show an eye.
   - **Change:** show eye and lock toggles on row hover (C7).
8. **The Add menu** (`add-menu.png`) lacks Light, Camera and Empty.
   - **Change:** sections for Mesh, Part, Sketch, Light, Camera, Empty and Import.

### B6. Empty states

1. **The empty scene** (`empty-scene.png`, "Start a model") is good. Keep it.
   - **Change:** add "Open…" and up to three recent files, because a new window is the
     natural place to open work.
2. **No selection** (`no-selection.png`) shows a "Nothing selected" placeholder in the
   inspector, which wastes a full column.
   - **Change:** fall back to a Scene summary: object counts by type, the World, the active
     camera, a link to the Render tab, and the hint "Click an object to edit it".
3. **New surfaces need empty states** (modifiers, timeline, nodes, UV, agent). Each spec in C
   gives one line of text and at most one action.

### B7. Discoverability

**Keep**
- Status bar keycap hints that change with context.
- The palette's "For selection" and "Recent" groups (`commands-mesh.png`).
- Typed expressions with units.
- The adjust-last-operation panel (`tools-adjust.png`).
- The shading pie.

**Gaps**
- Render settings are hidden by mode.
- There is no Light in Add.
- The help overlay cannot be checked (B9).
- New modes and tools must ship with palette entries and help-overlay rows. This is a
  release check (D2).

### B8. Strengths to protect

- The Draw mode toolbar.
- Snapping glyphs.
- Viewport value labels ("0.14 m").
- The Extrude HUD with New, Join, Cut and Intersect, Auto and Done.
- The part status line ("Up to date · 19 faces · 20k triangles").
- Axis-coloured field stripes.
- The "Start a model" empty state.
- Dimmed export formats with reasons ("Needs a CAD part").

Blender has none of these at this quality.

### B9. Capture and state bugs that block review

1. **Animated overlays capture at zero opacity.** Nine scenarios are affected:
   - help and help-paper
   - shader-editor
   - preview-lighting
   - view-menu and timeline-menu
   - theme-picker
   - stl-export
   - updates

   The harness should wait MOTION_BASE (150 ms) plus two frames after opening an overlay, or
   set motion to zero in capture mode.
2. **The viewport lags the theme** (B4.5).
3. **Stale status bar messages.** "Object name · Enter apply · Esc cancel" stays in
   `render-tab.png` and `inspector-scrolled.png`. "Color theme · Supersolid Dark" persists
   across scenarios.
   - Transient messages should expire after 4 s, or when focus leaves the field.
   - Capture scenarios should reset them.
4. **Window size.** Captures are 1512 x 884 logical, not 960, because the display clamps
   window height. The harness should log the actual size. [SHOTS-UI.md](SHOTS-UI.md) covers
   how to get 960.

## C. Specs

All sizes are logical px at 1512 x 960. Tokens come from `ui/tokens.rs`:

| Group | Tokens |
| --- | --- |
| Spacing | SP_1 4, SP_2 8, SP_3 12, SP_4 16 |
| Control heights | H_SM 24, H_MD 28, H_LG 32 |
| Radii | R_SM 5, R_MD 7, R_LG 10 |
| Type | TEXT_SM 11, TEXT_MD 12, TEXT_LG 13 |

Shortcuts are written for macOS. On Windows and Linux, ⌘ is Ctrl and ⌥ is Alt. A key named
"in X focus" works only while that surface has keyboard focus.

### C0. Shared frame

**Layout skeleton**

```
+----------------------------------------------------------------------------------------------+
| o o o  Studio study        [Object | Edit | Sculpt | Draw]     [Search commands  ⌘K] (t)(o)(s) [Export v] |  40
+----+---------------------------------------------------------------------+-------------------+
|rail| [Vertex Edge Face] [X-ray] [Prop.] [Snap] [UV]        [view controls]| Scene      (q)(f)(+)|
| 44 |                                                                     |  World            |
|    |                                                                     |  v Collection   6 |
|    |                         viewport                                    |    Bracket        |
|    |                                                                     |    Key light 900 W|
|    |                                                                     +-------------------+
|    |                  [ one tool HUD bar, bottom center ]                | [Object|Material|Render]
|    | [adjust last op]                                                    |  header           |
+----+---------------------------------------------------------------------+  tab content      |
| [Timeline] [Nodes] [Code] [Agent]                       [split] [hide]  |                   |  32
| dock content (default 280, remembered per tab)                          |                   |
+-------------------------------------------------------------------------+-------------------+
| hints from context                                   Agent · 3 changes   Ready   42 ms      |  26
+----------------------------------------------------------------------------------------------+
```

**Modes**
- The title bar switcher has exactly four modes: Object, Edit, Sculpt and Draw.
- Each segment is 28 px tall and shows an icon plus label.
- UV is a split inside Edit. Animation is a dock tab available in every mode. Nodes and Code
  are dock tabs.
- There are no workspaces.

**Sidebar**
- The sidebar stays full height. It defaults to 304 px and ranges from 240 to 560.
- The outliner sits above the inspector, with the existing draggable divider.

**Inspector tabs**
- A strip of three tabs, 32 px tall, at 12 px. The active tab has a 2 px accent underline.
- The strip sits directly under the outliner divider, above any header.
- Object and Material start with the object header. Material shows a "No material" empty
  state for lights, cameras and empties. Render starts with the scene header.

**Dock**
- Spans the viewport width under the viewport.
- Tab strip: 32 px, with tabs 28 px tall at 12 px plus a 14 px icon.
- Height: 280 px by default. Min 140 px, max 65% of the content height.
- Each tab remembers its own height: Timeline 220, Nodes 320, Code 320, Agent 240.

| Action | Result |
| --- | --- |
| Drag the top edge | Resizes the dock |
| Double-click the top edge | Resets the height |
| Click the active tab | Collapses the dock to its 32 px strip |
| ⌘J | Hides or shows the whole dock |
| ⌘⌥1 to ⌘⌥4 | Selects Timeline, Nodes, Code, Agent |
| Split button, or drag a tab to the right half | Shows two tabs side by side, 50/50, with a draggable divider |
| Esc in any dock tab | Returns focus to the viewport |

- The dock never covers the viewport. The viewport shrinks, and floating clusters move with
  its bottom edge.

**HUD grammar** (shared by every tool in C2, C9 and C10)
1. **Start.** A key, a rail button or the palette starts the tool. The viewport shows a live
   preview.
2. **Pointer pill.** A 20 px pill (raised surface, R_LG, 11 px tabular) sits 16 px below and
   right of the pointer. It shows the primary value: "2 cuts", "0.08 m", "Radius 48 px".
3. **HUD bar.**
   - A single 40 px bar holding 28 px controls, bottom center, 16 px above the dock or the
     viewport edge.
   - It contains fields, toggles and the Done button.
   - Each toggle shows its keycap.
   - Done is the only accent-filled button in it.
4. **Input.**
   - Typing digits replaces the primary value, and expressions with units work.
   - Tab moves to the next field.
   - Return commits. Esc or right click cancels.
5. **After commit.** The adjust panel (bottom left, 260 px max) shows the same fields and can
   re-run the operation until the next edit.
6. **Status bar.** It lists the tool's keys while the tool runs.

**Field anatomy** (one component everywhere: inspector, HUD, nodes, adjust panel)
- 24 px control inside a 28 px row.
- Left slot 12 px: key diamond (C8), shown when the value is animatable and either animated
  or hovered.
- Value: 12 px tabular, with the unit as a faint suffix.
- Right slot 16 px: socket dot (C3), shown on material values only.
- Bounded values get a neutral fill bar.
- Hover cue as described in B5.1.

### C1. Modifier stack

**Placement**
- The first section of the Object tab for meshes, under the object header and above Transform.
- In Edit mode it sits under the Edit actions.
- Part history uses the same component for its feature rows.

```
Modifiers  3                                      [+ Add]  [...]
| ::  (sub)  Subdivision     Level 2 · render 3       (eye) (...)
| ::  (mir)  Mirror          X · clip                 (eye) (...)
==== Showing up to Mirror · drag to change ======================
| ::  (bev)  Bevel           0.08 m · 3 segments      (eye) (...)   dimmed below the marker
```

**Header**
- 32 px. "Modifiers" at 13 px semibold, then the count in text_faint.
- "+ Add" is a 24 px neutral button. ⋯ opens a menu: Apply all, Collapse all, Copy stack to
  selected.

**Add popover**
- 320 px wide, max 420 px tall, anchored under "+ Add".
- The search field is focused when it opens.
- Sections, each 24 px tall at 12 px: Generate, Deform, Normals, UV.
- Items are 28 px: glyph, name, and a one-line description in text_faint.
- ↑↓ moves, Return adds.
- Recently used items appear first while the query is empty.
- The palette accepts "Add modifier: Mirror".

**Row (32 px)**

| Part | Size | Notes |
| --- | --- | --- |
| Grip | 12 px | Visible on hover |
| Glyph | 16 px | |
| Name | 12 px medium, min 120 px | Never truncated before the summary. The summary truncates first. |
| Summary | 11 px text_faint | |
| Eye toggle | 24 px | |
| Overflow ⋯ | 24 px | Show in Edit mode, On cage, Show in render, Apply, Duplicate, Copy to selected, Delete |

- Clicking a row expands its body: property rows indented 24 px, ROW_H 28, LABEL_W 84.

**States**

| State | Look |
| --- | --- |
| Hidden (eye off) | Name in text_faint. "Hidden" at the start of the summary |
| Error (for example a Boolean with no target) | Danger glyph replaces the type glyph. Summary in danger ("Needs a target object") |
| Below the rollback marker | Rows at 50% opacity. The viewport shows the stack up to the marker |
| Dragging | The row lifts (overlay surface, shadow). A 2 px accent insertion line shows the drop point |

**Rollback marker**
- A 2 px accent line between rows, labelled in 11 px.
- Drag it to change how much of the stack is shown, or ⌥-click any row's eye to move the
  marker below that row.
- This replaces Blender's per-modifier viewport, render and cage toggles with one visible
  idea.

**Viewport gizmos on row hover**
- Mirror shows its plane: axis color at 10% fill with a dashed outline.
- Array shows an offset arrow. Dragging it sets count and offset through the HUD.
- Bevel highlights the affected edges.
- Gizmos appear only while hovering or while the row is expanded.

**Keyboard, in stack focus**

| Key | Action |
| --- | --- |
| ↑ ↓ | Move between rows |
| Space | Expand or collapse |
| ⌥↑ ⌥↓ | Reorder |
| F2 | Rename |
| ⌘D | Duplicate |
| Delete | Remove |
| H | Toggle visibility |

- In the viewport, ⌃1 to ⌃5 set the Subdivision level, adding Subdivision if it is missing.

**⌘B in Object mode**
- On a mesh, it adds Bevel (width 0.02 m, 3 segments, limit by angle 30°) and goes straight
  into the width drag HUD.
- On a part it stays Chamfer, which is also non-destructive.

**Empty state**
- One text_faint line: "Stack effects like Mirror or Subdivision without changing the mesh."
- Plus the "+ Add" button. There is no illustration.

**Initial set**

| Category | Modifiers | Priority |
| --- | --- | --- |
| Generate | Subdivision, Mirror, Array, Bevel, Solidify, Boolean | P0 |
| Generate | Weld, Remesh, Decimate, Multires | P1 |
| Deform | Displace, Simple deform, Smooth | P1 |
| Normals | Weighted normal, Smooth by angle | P1 |
| UV | UV project | P2 |

### C2. Edit tools

The Edit sub-toolbar (top left, 32 px) holds:
- the Vertex / Edge / Face segmented control
- X-ray toggle
- Proportional chip
- Snap chip
- UV chip

The Edit actions grid in the inspector has six visible 28 px buttons with keycaps: Extrude,
Inset, Loop cut, Knife, Bevel, Merge. More reveals Bridge, Subdivide, Triangulate, Flip
normals and Normals out. All tools follow the HUD grammar (C0).

**Loop cut (⌘R)**

*Hover phase*
- An accent dashed 1.5 px preview follows the edge ring nearest the pointer.
- Wheel, + or −, or typed digits set the cut count (1 to 64). The pill reads "2 cuts".
- Where the ring meets a triangle or n-gon, the preview ends in a warning (amber) dashed
  stub, and the pill reads "Loop stops at a triangle".

*Click, then slide phase*
- Drag slides the new loops along their edges (−1 to 1). The pill reads "Slide 0.25".
- E toggles Even. F flips the even side.
- Return or a click commits. Esc keeps the cut centered and ends.

HUD: `Cuts [2]  Slide [0.00]  Even E  Flip F  Smoothness [0]  [Done]`

*Adjust panel:* the same fields.

**Knife (K)**

*Pointer*
- A 16 px crosshair.
- Snap glyphs come from Draw mode: endpoint square, midpoint triangle, edge point circle,
  face center cross. Each has a hover label.

*Segments*
- 1.5 px accent while being placed, with labels for length ("0.42 m") and angle to the
  previous segment ("30°").

*Keys*

| Key | Action |
| --- | --- |
| Click | Places a point |
| Hold ⌃ | Places freely, no snapping |
| A | Toggles 15° angle snap |
| X | Toggles cut through, which also cuts hidden faces |
| Backspace | Removes the last point |
| Double-click | Ends this cut and starts a new one |
| Return | Commits all cuts |
| Esc | Cancels |
| Typing digits, then Tab | Sets the current segment's length, then its angle |

HUD: `Snap [on]  Angle snap A  Cut through X  Points 3  [Done]`

*Extra (P1):* "Cut with sketch" projects the selected Draw sketch onto the mesh along the
view or the sketch normal.

**Bevel (⌘B in Edit mode, edges or vertices)**

*Live controls*
- Pointer distance from the selection's center sets width. The pill reads "0.08 m".
- The wheel steps segments.
- P, then drag, sets profile (0 to 1, 0.5 is round).
- C toggles Clamp overlap. V switches to vertex bevel.
- Width labels sit on one representative edge in the viewport.
- When clamping takes effect, the pill turns amber: "Clamped at 0.12 m".

HUD: `Width [0.08 m]  Segments [3]  Profile [0.50]  Clamp C  Vertices V  [Done]`

*Adjust panel*
- A 60 x 60 profile thumbnail with a draggable shape point.
- Profile presets: Round, Flat, Concave.
- Under More: width mode (Offset, Width, Depth, Percent) and miter types.

**Merge (M)**
- Opens a 200 px popover at the pointer: At center, At cursor, Collapse, At first, At last,
  By distance.
- By distance opens the HUD with "Distance [0.0001 m]" and a live count, "Will remove 12".
- After the merge, the status bar says "Removed 12 vertices · ⌘Z to undo".

**Delete and dissolve**
- Delete removes what is selected in the current component mode, with no menu. The status bar
  says "Deleted 4 faces".
- ⇧Delete dissolves it. The palette also offers "Limited dissolve" (HUD: Angle [5°]).
- This replaces Blender's X menu of 10+ items with two keys and the palette.

**Bridge** (palette and Edit actions)
- Needs two selected edge loops.
- HUD: `Cuts [0]  Twist [0]  Smoothness [0]  Merge  [Done]`.
- With the wrong selection, it does not run. The status bar says why: "Select two edge
  loops".

**Proportional editing (O)**
- Toggles proportional editing. The Proportional chip shows "Proportional · Smooth · 1.0 m".
- During G, R or S, the wheel or [ and ] scale the radius.
- The viewport draws a dashed ring with the pill "Radius 1.0 m".
- The chip popover (240 px) shows seven falloff thumbnails at 40 x 24: Smooth, Sphere, Root,
  Inverse square, Sharp, Linear, Constant.
- It also has a "Connected only" toggle (⌥O).

**Loop select**
- ⌥-click or a double-click on an edge selects its loop. ⌥⌘-click selects its ring.
- Hovering with ⌥ held previews the loop.

### C3. Material tab (OpenPBR)

One surface model, OpenPBR, replaces the PBR / Glass / Custom shader kinds:
- Glass becomes a preset (transmission weight 1).
- Custom becomes a Code node and the Code tab (C5).

```
[Object | Material | Render]
(ball 96)  Jade                         v   2 users  [...]
           [ swatches 8 x 30 px, 2 rows when the sidebar is narrow ]
Essentials
  Color       [## #6FB89F            ]  o
  Metalness   [=====---------- 0.00 ]  o
  Roughness   [=======-------- 0.35 ]  o
  Opacity     [===============  1.00 ]  o
Lobes
  > Specular        [ 1.00 ]
  > Transmission    [ 0.00 ]          (dimmed)
  > Subsurface      [ 0.00 ]          (dimmed)
  v Coat            [ 0.40 ]
      Color        [## white ]  o
      Roughness    [ 0.10 ]     o
      IOR          [ 1.50 ]
      More: anisotropy, rotation, darkening
  > Fuzz            [ 0.00 ]          (dimmed)
  > Emission        [ 0 nits ]        (dimmed)
  > Thin film       [ 0.00 ]          (dimmed)
  > Geometry        thin walled off · normal map none
```

**Header**
- A material picker (28 px). Its dropdown lists scene materials with 24 px thumbnails, plus
  New material and Duplicate.
- A "2 users" chip. Clicking it selects those objects.
- ⋯ menu: Copy, Paste, Reset, Save as preset.

**Preview**
- A 96 px ball rendered with the material-preview path in the current preview lighting.
- It updates live at 10 fps or less while you drag.
- A click cycles the preview shape: sphere, cube, cloth.

**Presets**
- 30 px swatches with names in tooltips: Jade, Porcelain, Copper, Graphite, Glass, Rubber,
  Car paint, Velvet.
- Hover previews the preset on the ball and the object. Click applies it.

**Essentials**

These four rows are always visible:

| Row | OpenPBR parameter |
| --- | --- |
| Color | base_color |
| Metalness | base_metalness |
| Roughness | specular_roughness |
| Opacity | geometry_opacity |

**Lobes**

Each lobe is a 28 px disclosure row: chevron, lobe name, and the weight as an inline bounded
field.

| Lobe | Weight 0 behavior | Primary parameters | More |
| --- | --- | --- | --- |
| Specular | n/a, default 1 | color, IOR | roughness anisotropy, rotation |
| Transmission | dimmed, collapsed | color, depth (m) | scatter, scatter anisotropy, dispersion scale, Abbe number |
| Subsurface | dimmed, collapsed | color, radius (m) | radius scale (RGB), scatter anisotropy |
| Coat | dimmed, collapsed | color, roughness, IOR | roughness anisotropy, darkening |
| Fuzz | dimmed, collapsed | color, roughness | |
| Emission | dimmed, collapsed | luminance (nits), color or Kelvin | |
| Thin film | dimmed, collapsed | thickness (nm), IOR | |
| Geometry | always shown | thin walled, normal map | tangent, coat normal |

**Disclosure rules**
- A lobe at weight 0 is collapsed, and its name and weight show in text_faint.
- Raising the weight above 0 expands the lobe once. The user's later collapse is remembered.
- More is a 24 px text button inside the lobe. Its state is remembered per user, not per
  material.
- Labels are at most 12 characters and use plain words. Longer OpenPBR names become a short
  label inside a sub-group ("Rotation" under Coat), with the spec name in the tooltip.

**Socket dot** (right slot of each value)
- An 8 px circle with a 16 px hit target. Hollow means unconnected.
- A click opens a 220 px popover: Image texture…, Noise, Voronoi, Checker, Gradient, then
  "Open in Nodes".
- A connected value replaces its field with a chip. For example "Noise texture ›" with the
  dot filled in the socket color (C4). The chip jumps to that node in the Nodes tab.
- A mapping chip follows image textures: Box, Sphere, Plane, UV.

**Color picker** (240 px popover)
- A 200 x 140 saturation and value square, with a 12 px hue strip.
- A hex field (display sRGB) and an RGB / HSV toggle. Numeric RGB is labelled "Linear".
- A Kelvin field (1000 to 40000 K) for Emission, light color, and any color on request.
- An eyedropper that picks from the viewport.
- A row of 8 recent colors.

**Empty state** (object with no material)
- "This object uses the default surface." with [New material] (neutral).

**Units**
- Thin film thickness in nm (500 nm default).
- Subsurface radius and transmission depth in m.
- Emission luminance in nits, which the tooltip explains as "brightness of the surface".

### C4. Node material editor (dock: Nodes)

The node editor holds the same data as the Material tab. Editing either updates both.

**Toolbar** (32 px, top of the tab)
- Material picker, then a breadcrumb for groups ("Jade › Bark group").
- Add (opens search), Previews toggle (P), Frame all, Mini-map toggle.
- An error count chip, if there are errors.

**Canvas**
- Sunken background (#121315).
- Dot grid: 1 px dots every 20 px at 6% text, and every 100 px at 10%.
- Zoom from 25% to 200%. Pan with the middle mouse, space-drag or a two-finger scroll.
- Zoom with pinch or ⌘ plus scroll.

**Node look**

| Part | Spec |
| --- | --- |
| Width | 200 px default, 140 px for math and converter nodes. Drag the right edge to resize from 140 to 400 |
| Body | Overlay surface (#232428), 1 px border (#303237), R_MD |
| Header | 28 px. Neutral raised fill, 12 px semibold title, collapse chevron, preview toggle |
| Category stripe | 3 px along the top edge of the header |
| Rows | 24 px. Inputs on the left, outputs on the right. Unconnected inputs show an inline field using the shared field anatomy |
| Selected | 1.5 px accent outline |
| Active | 2 px accent outline plus an accent_soft header tint |
| Muted (M) | Body at 50% opacity, a "Muted" chip in the header, a dashed pass-through link |
| Error | Danger border, danger icon in the header, message on hover and in the toolbar chip |

**Category stripes** (no purple anywhere)

| Category | Color |
| --- | --- |
| Input | blue-grey #8a98ab |
| Texture | copper #c98b5e |
| Shader | green #6fd39a |
| Color | yellow #e3c35a |
| Vector | blue #5f9ff5 |
| Math and converter | grey #9ca3ad |
| Output | red #f2757a |
| Group | teal #5fb0a0 |

**Sockets**
- 10 px, with a 20 px hit target.
- Shape carries meaning as well as color, so color-blind users can read them:
  - circle: single value
  - diamond: value that varies over the surface
  - square: resource (image, string)

| Type | Color |
| --- | --- |
| Float | #a8adb6 |
| Integer | #5fb0a0 |
| Boolean | #e58f6f |
| Color | #e3c35a |
| Vector | #5f9ff5 |
| Shader / closure | #6fd39a |
| String | #9fb7c9 |
| Image | #c98b5e |

The socket tooltip always names the type.

**Links**
- 2 px cubic curves in the output socket's color at 70%. A selected link is 3 px at 100%.
- An implicit conversion (for example color to float) shows a 6 px converter dot at the
  midpoint, with a tooltip.
- An invalid link is red and dashed, with an explanation on hover.

**Link interaction**

| Action | Result |
| --- | --- |
| Drag from a socket | Compatible sockets brighten. Incompatible ones drop to 30%. Snaps within 16 px |
| Drop on a node body | Connects to its first compatible socket |
| Drop on empty canvas | Opens search, filtered to nodes with a compatible input, and connects automatically |
| ⌘-drag across links | Draws a red dashed cut line that cuts them |
| ⌥-drag a link end | Detaches it |
| ⇧-drag from an output with links | Moves all of them |
| Double-click a link | Adds a reroute dot |
| Drag a node over a link | Highlights the link. Dropping inserts the node |
| ⌘⇧-click a node | Previews that node's output on the selected object |

While previewing a node's output, a viewport pill reads "Previewing Noise texture · Esc to
stop". This replaces Blender's Viewer node chore.

**Search to add** (Space or ⇧A, in Nodes focus)
- A 360 px popover at the pointer.
- A search field with fuzzy matching, recently used first.
- Results are grouped by category, with the stripe color as a 3 px left bar.
- Hovering a result previews its sockets.
- Return places the node at the pointer.

**Previews**
- A 200 x 120 thumbnail under the header.
- Shaders show a lit sphere. Colors and textures show a flat swatch. Floats show grayscale.
- On by default for texture and shader nodes, off for math.
- P toggles previews on the selected nodes.
- They render on the material-preview path at 10 fps or less, and pause off screen.

**Default graph:** OpenPBR Surface feeds Material Output. A Material tab with no textures
shows exactly these two nodes.

**Frames and mini-map**
- ⌥F wraps the selection in a frame with an editable label.
- The 160 x 100 mini-map in the bottom-right corner appears when the graph is larger than the
  view.

**Keys, in Nodes focus**

| Key | Action |
| --- | --- |
| F | Frame selection |
| Home | Frame all |
| ⌘G | Group |
| ⌘⇧G | Ungroup |
| Tab | Enter or exit a group |
| H | Collapse node |
| M | Mute |
| Delete or X | Delete |
| ⌘D | Duplicate |
| ⌘C, ⌘V | Copy, paste |

**Empty and error states**

| Situation | Message | Action |
| --- | --- | --- |
| Nothing selected | "Select an object to see its material." | none |
| No material | "This object has no material." | [New material] |
| Compile error | Banner: "1 node has an error. The viewport shows the last working material." | |

### C5. Shader code editor (dock: Code)

The current modal (`overlays/shader.rs`) becomes this tab. The scene stays visible while you
type.

```
[Jade · surface.wgsl]  WGSL   (Compiled · 12 ms)   Live apply [on]   [Apply ⌘↩] [Revert] [...]
+---------------------------------------------------------------+--------------------------+
| 44px gutter | code, 12 px mono, 18 px lines                    | Problems  (2)            |
|  1  // @ui slider min=0 max=1 default=0.5                      |  x 14:9  unknown ident.. |
|  2  var<uniform> rim: f32;                                     |  ! 22:3  unused variable |
| ...                                                            | Parameters               |
| 14  let n = noize(p);   ~~~~~ squiggle                         |  Rim     [====---- 0.50] |
|                                                                | Presets                  |
|                                                                |  (40) Checker            |
|                                                                |  (40) Fresnel rim  ...   |
+---------------------------------------------------------------+--------------------------+
```

**Language**
- WGSL only, on native and in the browser. The renderer translates it for Metal.
- The entry signature is a locked first block with hover docs for every input and output
  field.

**Compile**
- Compiles 300 ms after typing stops.
- The header status pill shows one of: "Compiled · 12 ms" (success color), "Compiling…"
  (text_muted), or "2 errors" (danger).
- With Live apply on (the default), a successful compile updates the viewport.
- A failed compile keeps the last good shader. The pill says "Showing last working version".
- ⌘↩ applies when Live apply is off. Revert restores the last applied code.

**Diagnostics**
- Squiggles: danger for errors, warning color for warnings.
- Gutter icons. A hover card shows the message and any quick fix.
- F8 and ⇧F8 step through problems. The Problems list (right column, 280 px) jumps to the line
  on click.

**Parameters**
- A comment of the form `// @ui slider min= max= default=` above a uniform turns it into a
  field here.
- The same field appears in the Material tab under "Custom parameters". Those values are
  animatable and keyable.

**Presets**
- Each preset is a 40 px thumbnail with a name and one line of description: Checker,
  Triplanar noise, Fresnel rim, Toon ramp, Wood rings, Hex tiles, Iridescent film.
- Applying a preset over edited code asks inline: [Replace code] [Insert as function].

**Editor behavior**
- The app's monospace face at 12 px, with theme syntax colors.
- Bracket matching, ⌘/ to comment, ⌘F to find, ⌥↑↓ to move a line, ⇧⌥F to format.

**Focus and links**
- Esc returns focus to the viewport. The tab stays open.
- A Code node (P1) wraps a snippet as a node, so custom code composes with the graph.

**Empty state** (material without custom code)
- "Write WGSL to shade this surface. Start from a preset or from the OpenPBR template."
- Buttons: [Start from template] [Browse presets].

### C6. Render settings (inspector: Render)

The Render tab is scene-scoped and looks the same in every viewport mode.

```
(scene) Studio study
[ Render image ]  accent, full width, 32 px     Render animation   (output summary)
1920 x 1080 · PNG 16-bit · ~1 min 40 s at Final
Quality       [Draft | Preview | Final | Custom]
Samples       [ 1024 ]     Noise threshold [0.010]     Time limit [off]
Light paths   Bounces [12]                                         More
Clamp         Direct [off]  Indirect [10.0]
Denoise       [on]  Quality [High]                                 More
Color         Exposure [0.0 EV]  View [AgX v]  Look [None v]  Display [sRGB v]
World         (HDRI thumb) Courtyard · 1.0 · 0°        Edit in World
Output        Resolution [1920] x [1080]  Scale [100%]  Aspect [16:9 v]
              Format [PNG v] [16-bit]  Transparent background [off]
Camera        Render from [Camera v]
```

**Render image**
- The only accent-filled button in the tab.
- While rendering it becomes a progress bar inside the button: "312 / 1024 · 48 s left",
  with Stop on hover.
- The result opens in a 2-up view in the viewport (render and live), not in a new window.

**Quality presets**

| Preset | Samples | Noise threshold | Total bounces | Denoise |
| --- | --- | --- | --- | --- |
| Draft | 32 | none | 4 | on |
| Preview | 128 | 0.03 | 8 | on |
| Final | 1024 | 0.01 | 12 | on, high quality, albedo and normal prefilter |

- Editing any value switches the preset to Custom and shows which values differ.
- The ETA comes from the last render.

**Light paths, under More**
- Diffuse 4, Glossy 4, Transmission 12, Volume 2, Transparent 16.
- Caustics: reflective and refractive toggles.
- Filter glossy.

**Denoise, under More**
- Viewport start sample (default 1).
- Prefilter: Accurate, Fast, None.
- Denoise viewport (default on).

**Color**
- View transform: AgX (default), ACES 2.0, Khronos PBR Neutral ("for product shots"),
  Standard.
- Each option has a one-line note in its menu.
- Exposure in EV, from −10 to +10.
- Look: None, Medium high contrast, High contrast.
- Display: sRGB, or Display P3 when the monitor supports it.

**World**
- A thumbnail plus a summary line. "Edit in World" selects the World row in the outliner.
- Preview HDRI settings stay in the lighting popover, which gains a "Use scene world"
  toggle.

**Output**
- Aspect presets: 1:1, 4:5, 4:3, 3:2, 16:9, 2.39:1.
- Formats: PNG 8 or 16-bit, EXR half or float, JPEG.
- "Render animation" writes the frame range to a folder chosen once and shown in the summary.

**Camera:** Render from the active camera, or from the current view (today's behavior), with
a lens readout.

**Never hidden**
- No setting here depends on the viewport mode.
- Settings that only affect the final render show "Final only" in the tooltip, not by hiding.

### C7. Lights in the outliner and inspector

**Data**
- Real light objects with the core `LightKind` values: Point, Spot, Area, Sun.
- The startup "Key · area light" becomes an Area light named "Key light" at 900 W.
- Emissive meshes stay valid lights through the Emission lobe.

**Outliner rows** (28 px)
- The kind glyph is tinted with the light's color, for example a warm bulb at 3200 K.
- Then the name, then the power in text_faint, right aligned ("900 W").
- Eye and lock appear on hover.
- A World row is pinned at the top of the scene ("World · Courtyard HDRI").
- Cameras show the lens ("45 mm"). The active camera's glyph is filled.

**Outliner header**
- A search icon (⌘F in outliner focus) and a filter icon.
- The filter popover has type toggles (Meshes, Parts, Lights, Cameras, Sketches, Empties)
  and "Only selectable".
- While any filter is active, a 24 px chip row under the header shows the active filters,
  each removable.

**Add menu**
- A Light section: Point, Spot, Area, Sun.
- "Three-point rig". It places key, fill and rim area lights sized to the selection's bounds,
  aimed at its center, as one undo step.

**Inspector (Object tab, light selected)**

```
(area) Key light                                   Light
Kind        [Point | Spot | Area | Sun]   (icon + label each)
Color       [## 5600 K           ]  Kelvin [on]
Power       [ 900 W ]                (Sun: Strength [3.0 W/m2])
Shape       [Square | Rectangle | Disk | Ellipse]   Size [1.0 m] ( x [0.5 m] )
  (Spot)    Cone [45°]  Blend [0.15]
  (Point)   Radius [0.10 m]
  (Sun)     Angle [0.5°]
More        Cast shadows [on]  Visible to camera [off]  Spread [180°]  Max bounces [default]
Transform   (collapsed)
```

**Viewport gizmos** (selected light)
- An area light shows its outline with four edge handles to resize. Spot shows its cone, with
  a ring handle for the angle.
- An aim handle (a 10 px circle on a dashed line) drags the target. It snaps to surfaces
  under the pointer, so "point at the bracket" is one drag.
- All of these follow the HUD grammar, with pill values ("Size 1.2 m", "Cone 40°").

**Solo:** ⌥-click a light's eye to render only that light. A viewport pill reads "Solo: Key
light · Esc to restore".

**Look through:** in the ⋯ menu ("View from light"), for aiming spots and areas.

### C8. Animation: timeline and dope sheet (dock: Timeline)

```
[(rec)] [|<] [<] [>] [>|]  Frame [ 36 ]  Range [1]-[120]  [24 fps v]  [loop]   Keying [Transform v]   [Keys | Curves]  [snap] [fit]
+---------------------- 220 -----------+--------------------------------------------------------------+
| Summary                              | 0    10    20   |36  40    50    60    70    80    90   100   |  ruler 24
| v Cube                               |  <>               <>             <>             <>       <>  |  rows 24
|     Location                         |  <>-------------- <>  (ease)     <>             <>       <>  |
|     Rotation                         |  <>               <>             <>             <>       <>  |
|     Scale                            |  <>                                     <>                <>  |
| > Key light                          |                                                              |
+--------------------------------------+--------------------------------------------------------------+
```

**Transport row** (32 px)

*Record (autokey)*
- A 24 px circular toggle.
- When on, it is filled danger. The dock's top border turns 2 px danger.
- The viewport gets a 2 px danger inset border and a top-center pill: "Recording keys ·
  click to stop".
- This is the one place danger color appears in a non-error state, so it cannot be missed.
  In Blender (B05) the autokey state is a small button.

*Other controls*
- Frame stepping, the frame field, range fields and a fps menu (24, 25, 30, 60, custom).
- Loop toggle. Keying set (Transform, Location only, All changed values).
- Keys / Curves view toggle. Snap to frames (on). Fit range.

**Ruler**
- 24 px, with frame numbers every 10 at default zoom. Steps adapt in 1, 2, 5 increments with zoom, the same as the
  Draw grid.
- A seconds or timecode toggle sits in the ⋯ menu.

**Playhead**
- 1 px in text color. Its frame tab (28 x 18 px) shows the frame number.
- While recording, the tab turns danger.
- Accent is not used for the playhead, because accent means selection.

**Channel list** (220 px)
- A Summary row, then object rows.
- Expanding an object shows property groups (Location, Rotation, Scale, material values).
- Expanding a group shows components, with axis color stripes as in Transform.
- Hovering a row shows its eye (mute) and lock.

**Keys**
- 9 px. Unselected keys are text_muted. Selected keys are filled accent.
- Shape shows interpolation: diamond for eased (default), square for linear, notched square
  for constant (stepped).
- A 2 px bar between two keys means the value holds.
- Hovering a key shows a tooltip: frame, value, interpolation.

**Keying**

| Input | Result |
| --- | --- |
| I over any field | Keys that value at the current frame (every component) |
| I in the viewport, Object mode | Keys the keying set for the selection |
| ⌥I | Removes the key |
| Field context menu | Insert key, Delete key, Clear animation, Copy path. Copy path gives, for example, `objects["Cube"].location` for agents and the CLI |

**Field diamonds** (left slot of every animatable field, C0)

| Diamond | Meaning |
| --- | --- |
| Hollow text_faint | Animated, no key on this frame |
| Filled accent | Key on this frame |
| Filled warning (amber) | Changed but not keyed |

When a value is changed but not keyed, the status bar says "Change not keyed · I to key, or
it resets on frame change". Blender loses these edits silently.

**Editing, in Timeline focus**

| Input | Action |
| --- | --- |
| Click | Selects a key |
| Drag on empty space, or B | Box select |
| G | Move, with HUD "Δ +12 frames" |
| S | Scale around the playhead |
| ⌘D | Duplicate, then move |
| Delete | Delete |
| ⌘C, ⌘V | Copy, then paste at the playhead |
| T | Interpolation and easing popover |
| M | Adds a marker |
| Space | Play or pause |
| ← → | Step one frame |
| ↑ ↓ | Jump to the next or previous key |

- ⇧Space plays or pauses from anywhere. Space stays the palette outside the Timeline.
- Snapping to whole frames is on. Hold ⌥ to drag freely.

**Easing popover (T)**
- A 280 px grid of 32 x 20 curve thumbnails: Linear, Constant, Ease in, Ease out, Ease in out,
  Back, Bounce, Elastic.
- It replaces Blender's separate interpolation and easing menus.

**Curves view** (lite graph, ⌃Tab or the toggle)
- Shows the selected channels as curves, normalized to −1..1 by default ("Normalize" toggle).
- Handles appear only on selected keys. V opens handle types: Auto, Auto clamped, Vector,
  Aligned, Free.
- The full graph editor (modifiers, drivers) is P2.

**Empty state**
- "Nothing is animated yet. Press I over any value to add a key, or turn on Record."
- Plus a Record button (neutral).

### C9. UV editor (split inside Edit mode)

**Open**
- The UV chip in the Edit sub-toolbar, ⌥U, or the palette "Show UV editor".
- The viewport splits 45/55, with the UV canvas on the left. The divider is draggable, and a
  double-click resets it.
- The UV canvas leaves with Object mode or a second ⌥U.

**Canvas**
- The 0 to 1 square sits on the sunken background.
- Content: an 8 x 8 grey checker by default, or the material's base color image when there is
  one. Menu: Checker, Image, Stretch.
- Grid: hairlines at 0.1 and border-color lines at 0.5.
- Pan and zoom match the node canvas.

**Islands and selection**
- Islands get a 12% tint from a rotating set (mint, blue, amber, coral, green, cyan; no
  purple). Selected islands get accent_soft.
- Vertices are 6 px dots. Edges are 1.5 px, and 2 px when selected.

**Seams**
- 2 px danger lines, shown in both the 3D view and the UV view.
- Mark seam: ⌘E. Clear seam: ⌘⇧E.

**Sync selection** is on by default. Selecting in 3D selects in UV and the other way round.
Blender defaults to off, which confuses everyone.

**Live unwrap**
- On by default. Marking or clearing a seam re-unwraps the affected islands.
- Pinned vertices stay put. P pins, ⌥P unpins.

**Unwrap popover (U)** (260 px)
- Methods, each with a 40 px thumbnail: Angle based (default), Conformal, Smart project
  (angle 66°), Cube, Cylinder, Sphere, From view.
- Margin [0.02], Correct aspect [on].

**Toolbar** (32 px, top of the UV pane)

`[Unwrap U] [Pack] [Straighten] [Align v] | [Checker v] | Texel [512 px/m] [Match density]`

- Pack has a Margin popover and a "Rotate to fit" toggle.

**Footer** (24 px)
- "6 islands · 61% coverage · stretch 0.03 · 512 px/m".
- In Stretch mode a legend shows the heatmap colors: blue #5f9ff5 for compressed, neutral,
  coral #f2757a for stretched.

**Transforms**
- G, R and S follow the HUD grammar.
- With an image, snapping uses texel steps.

**Empty state** (no UVs)
- A centered card: "No UVs yet. Mark seams with ⌘E, or unwrap now."
- [Unwrap] uses an accent fill, because it is the commit for this pane.

### C10. Sculpt: brushes and HUD

**Mode:** Sculpt is the fourth title bar mode. Entering it on a mesh with too little density
shows the coarse-mesh banner (below).

**Tool rail**
- Ten brushes: Draw, Clay strips, Inflate, Smooth, Flatten, Crease, Grab, Snake hook, Pinch,
  Mask.
- Then a More button. It opens a 360 px popover grid of 64 px thumbnails with names: Layer,
  Blob, Fill, Scrape, Multiplane scrape, Elastic deform, Pose, Boundary, Cloth.
- The popover also offers "Save brush preset".
- W opens a brush pie of eight favorites, in the style of the Z shading pie.
- The palette accepts brush names ("clay").
- There is no permanent asset shelf. Blender spends about 100 px on one (B07).

**Cursor**
- The radius ring is 1.5 px at 80%, projected onto the surface normal.
- An inner dashed ring marks where the falloff starts.
- The ring is accent when adding and danger when subtracting. Hold ⌃ to invert temporarily.

**Sculpt bar** (HUD slot, 40 px, always shown in Sculpt mode)

`[Clay strips v]  Radius [48 px]  Strength [0.50]  [Add | Subtract]  Symmetry [X][Y][Z]  Falloff [v]  Stabilize [0.3]  Pressure [radius][strength]  Detail [0.02 m] [Remesh ⌘R]`

- Symmetry X is on by default.
- Radius can switch between px and m: "lock to scene" in the field's ⋯ menu.

**On-canvas adjust**
- F, then drag, sets the radius. The ring follows with the label "48 px".
- ⇧F, then drag, sets strength. The ring fills in proportion, with the label "0.50".
- Typing digits during either sets an exact value. Return confirms, Esc restores.
- In Sculpt mode F means radius, as in Blender. Home frames the mesh. This is the only
  mode-scoped key override, and it is listed in the help overlay.

**Masks**
- The Mask brush paints a mask.
- ⌥A clears the mask and ⌘I inverts it, the same keys as deselect and invert selection.
  A mask is the sculpt-mode selection.

**Coarse-mesh banner** (top center, 32 px pill)
- Appears when the brush radius covers fewer than about 12 vertices.
- Text: "This mesh is coarse for sculpting."
- Actions: [Remesh at 0.02 m, about 180k faces] [Dismiss].
- Blender lets the stroke fail silently.

**Multires and Remesh** live in the modifier stack (C1). The sculpt bar shows "Level 3 of 4"
when Multires is present.

### C11. Agent, CLI and WebMCP surfaces

**Agent tab** (dock)

```
Agent   [Pause agent]  [Skills]  [Copy connect command]               Claude via WebMCP · connected
v Run 14:02 · Claude via WebMCP · 6 calls · 4 changes                          [Revert run]
   14:02:31  [WebMCP]  scene.add_object    Added sphere "Lamp shade" at 0, 1.2, 0   ok  [Lamp shade]  (undo)
   14:02:33  [WebMCP]  material.set        Jade: coat weight 0 -> 0.4              ok  [Jade]        (undo)
   14:02:35  [WebMCP]  render.preview      Rendered 128 spp preview                 ok
   14:02:40  [WebMCP]  object.delete       Asked to delete "Torus"   needs approval  [Allow] [Deny]
> Run 13:40 · supersolid CLI · 2 calls · 2 changes
```

**Entry row** (28 px collapsed)
- Time (text_faint, tabular), then a source chip: CLI, WebMCP, or the skill name.
- Tool name in 12 px medium, then a plain-language summary.
- A result chip: ok in success color, error in danger, "needs approval" in warning.
- Object chips: clicking one selects and frames the object.
- Undo on hover.

**Expanded entry**
- Request and response JSON in 12 px mono, each with Copy.
- A change list in plain words: "Location: 0, 0, 0 to 0, 1.2, 0".
- "Copy as CLI" and "Copy as MCP call".

**Runs**
- Consecutive calls from one connection group into a run, with the header "Run time · source
  · N calls · N changes".
- Revert run is one compound undo step.

**Undo**
- Every call that changes the scene is one undo step, labelled "Agent: Added sphere 'Lamp
  shade'".
- Calls appear in Edit › Undo history among the user's own steps.

**Seeing changes**
- Objects an agent changed pulse once: a 1.2 s accent outline, eased out.
- Their outliner rows get a 6 px accent dot that fades after 10 s or when selected.
- With reduced motion, only the dot shows.

**Status bar**
- "Agent · 3 changes", with a live dot while connected. A click opens the Agent tab.

**Pause agent**
- New calls are rejected with "Paused by the user". Queued calls are listed as cancelled.

**WebMCP permission card** (browser build)
- A non-blocking 420 px card, top center of the viewport. Nothing modal covers the scene.
- Title: "An agent on this page wants to use Supersolid".
- Scopes: Read scene (always), Edit objects, Render, Export files. Each is a checkbox with a
  one-line explanation.
- Buttons: [Allow for this session] (accent), [Always allow on this site], [Deny].
- The agent's self-reported name appears in text_muted, marked as reported by the page.
- Deleting objects and writing files ask again, per call, unless "Always allow" covers them.

**Copy as CLI**
- Every palette command and every Undo history entry offers it (⌥↩ on the highlighted
  palette row).
- Example: `supersolid run scene.add_object --kind sphere --name "Lamp shade"`.
- The CLI name and verbs are a proposal. The registry decides them.

**Skills**
- A 280 px side list in the Agent tab: installed skills with name, description, and the
  commands they use.
- "Run" opens a form generated from the skill's arguments.

**Empty state**
- "No agent activity yet. Connect an agent with `supersolid mcp`, or allow WebMCP in the
  browser build."
- Plus [Copy connect command].

## D. Design rules for staying better than Blender

Each rule has a test that a reviewer can apply to a screenshot or a pull request.

1. **Fewer modes. Everything else is a panel.**
   - The rule: four modes (Object, Edit, Sculpt, Draw) and no workspaces. UV, nodes, code,
     timeline and agent are panels that open beside the viewport.
   - Test: a new feature that adds a mode or swaps the whole layout needs a written reason
     in its pull request.
2. **The command palette reaches everything.**
   - The rule: every action, setting and tool is a registered command with a label, a
     shortcut (if any) and a reason when it is disabled ("Needs two edge loops").
   - Settings accept values ("samples 256", "roughness 0.3").
   - The same registry feeds the CLI, agent skills and WebMCP.
   - Test: a lint fails when a UI control fires an action that is not in the registry.
3. **Direct manipulation with live numbers.**
   - The rule: every drag shows its value in a pointer pill and the HUD bar, and accepts
     typed expressions with units.
   - Every committed operation stays adjustable in the adjust panel until the next edit.
   - Test: in any tool screenshot, the primary value is readable without opening a panel.
4. **One HUD grammar.**
   - The rule: drag, type, Tab, Return, Esc, then adjust.
   - Tool HUDs are one 40 px bar, bottom center. The adjust panel is bottom left.
   - No tool invents its own placement.
   - Test: the HUD for loop cut, knife, bevel, extrude, sculpt and light resize appear in the
     same place and use the same field component.
5. **Sane defaults.**
   - The defaults:
     - Bevel in Object mode is non-destructive.
     - UV sync selection and live unwrap are on.
     - Denoise is on.
     - The view transform is AgX.
     - Lights are real objects.
     - X symmetry is on in Sculpt.
     - Render quality uses presets.
   - Test: a first-time user gets a good result without opening More.
6. **One visual language.**
   - One row anatomy: 28 px, an 84 px label, the shared field.
   - One stack metaphor: modifiers, part history and lobes all collapse the same way.
   - One numeric field.
   - One color meaning:

     | Color | Means |
     | --- | --- |
     | Accent | Selected or active, plus at most one commit button per surface |
     | Success | Ok |
     | Warning | Needs attention, or not yet saved or keyed |
     | Danger | Failed, destructive, or recording |

   - Test: no accent fill appears on a control that is merely "on".
7. **Nothing modal hides the scene.**
   - The rule: editors dock, popovers anchor to their trigger, confirmations are inline or
     non-blocking cards.
   - Test: in every shot, at least 60% of the viewport stays visible.
8. **State is always visible as a chip.**
   - Recording, proportional editing, snapping, solo light, node preview, agent connection
     and a paused agent each show a labelled chip or pill.
   - Each clears with one click or Esc.
   - Test: a screenshot shows any non-default state without hovering.
9. **Progressive disclosure, never hidden settings.**
   - The rule: rarely used values go under More inside their own group. Nothing hides
     because of an unrelated mode (see B1.2).
   - Test: every setting can be reached in two clicks from the tab that owns it.
10. **Text is plain and short.**
    - Sentence case. Labels of 12 characters or fewer.
    - Units shown inside values.
    - Error messages say what to do next.
    - Test: no label needs a tooltip to be understood. The tooltip adds the technical name.
11. **Browser parity.**
    - The rule: every shortcut has a browser-safe route.
    - Chords the browser reserves (⌘W, ⌘T, ⌘N, ⌘1 to ⌘8) are never the only route. ⌘R, ⌘D and
      ⌘J are captured only while the canvas or dock has focus.
    - Every action stays reachable from the palette.
    - Test: the help overlay lists a browser column.
12. **Measured every round.**
    - The eight shots in [SHOTS-UI.md](SHOTS-UI.md) are captured each round and scored
      against Blender's.
    - A shot cannot regress on any rubric criterion.
13. **Banned styling.** None of these appear anywhere in the product or its docs:
    - Eyebrow labels.
    - Monospace uppercase labels.
    - Purple gradients, and purple as a default accent.
    - Beige or cream surfaces.
    - Decorative counters such as 01, 02, 03.
    - Glowing orbs.
    - Decorative particles.
    - Em dashes.

    Node categories, socket colors and island tints in this document are chosen without
    purple. The Synthwave theme's pink is an opt-in theme, not a default.
